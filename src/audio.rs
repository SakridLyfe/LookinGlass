//! Game audio: the capture card's audio input played straight to the default
//! output, with volume and mute. Owned by the app, like a native game: it
//! appears in the mixer as LookinGlass and stops when the app closes.
//!
//! cpal handles the platform: the PipeWire host on Linux (both streams join
//! one `node.group`, so they run in the same graph cycle without drifting
//! against each other), WASAPI on Windows. The card's clock vs. the output
//! clock is reconciled by PipeWire's adaptive resampling on Linux; the ring
//! buffer below also trims any slow build-up.

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub struct Settings {
    /// Substring of the input device name/id; None = find the card by name.
    pub input: Option<String>,
    pub card_name: String,
    /// Frames per audio cycle requested (PipeWire quantum). 256 @ 48 kHz =
    /// 5.3 ms. The graph may run bigger cycles if another client forces them.
    pub quantum: u32,
    pub volume: f32,
    pub muted: bool,
}

#[derive(Default)]
pub struct Shared {
    volume: AtomicU32,
    muted: AtomicBool,
    pub underruns: AtomicU64,
    pub drops: AtomicU64,
    /// Smoothed estimate of capture → speaker latency (µs), and its max.
    pub latency_us: AtomicU64,
    pub latency_max_us: AtomicU64,
    in_lat_us: AtomicU64,
    /// Samples per input callback, as actually delivered.
    in_chunk: std::sync::atomic::AtomicUsize,
}

impl Shared {
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }
    pub fn set_volume(&self, v: f32) {
        self.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }
    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }
}

pub struct Audio {
    _input: cpal::Stream,
    _output: cpal::Stream,
    pub shared: Arc<Shared>,
    pub desc: String,
}

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;

fn host() -> Result<cpal::Host> {
    #[cfg(target_os = "linux")]
    {
        cpal::host_from_id(cpal::HostId::PipeWire).map_err(|e| anyhow!("PipeWire audio host: {e}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(cpal::default_host())
    }
}

fn name_of(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_default()
}

fn id_of(d: &cpal::Device) -> String {
    d.id().map(|i| i.to_string()).unwrap_or_default()
}

impl Audio {
    pub fn start(s: Settings) -> Result<Self> {
        let host = host()?;
        let inputs: Vec<cpal::Device> = host.input_devices().context("list audio inputs")?.collect();
        let pick = |d: &&cpal::Device| {
            let (name, id) = (name_of(d), id_of(d));
            match &s.input {
                Some(want) => name.contains(want.as_str()) || id.contains(want.as_str()),
                None => !s.card_name.is_empty() && name.contains(&s.card_name) && !id.contains("monitor"),
            }
        };
        let input = inputs.iter().find(pick).cloned().ok_or_else(|| {
            let names: Vec<String> = inputs.iter().map(|d| format!("{} [{}]", name_of(d), id_of(d))).collect();
            anyhow!("no audio input matching {:?} (have: {})", s.input.as_deref().unwrap_or(&s.card_name), names.join(", "))
        })?;
        let output = host.default_output_device().context("no default audio output")?;

        let q = s.quantum.clamp(64, 2048);
        let config = cpal::StreamConfig { channels: CHANNELS, sample_rate: RATE, buffer_size: cpal::BufferSize::Fixed(q) };
        let shared = Arc::new(Shared::default());
        shared.set_volume(s.volume);
        shared.set_muted(s.muted);

        // Interleaved stereo samples from the card, consumed by the output.
        let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity((q as usize) * 16)));
        let cap = (q as usize) * 2 * 8; // never hold more than 8 cycles

        let (ring_in, sh_in) = (ring.clone(), shared.clone());
        let input_stream = input
            .build_input_stream(
                config.clone(),
                move |data: &[f32], info: &cpal::InputCallbackInfo| {
                    let ts = info.timestamp();
                    let lat = ts.callback.duration_since(ts.capture).as_micros() as u64;
                    sh_in.in_lat_us.store(lat, Ordering::Relaxed);
                    sh_in.in_chunk.store(data.len(), Ordering::Relaxed);
                    let mut r = ring_in.lock().unwrap();
                    r.extend(data.iter().copied());
                    let cap = cap.max(data.len() * 4);
                    if r.len() > cap {
                        let extra = r.len() - cap;
                        r.drain(..extra);
                        sh_in.drops.fetch_add(1, Ordering::Relaxed);
                    }
                },
                |e| log::warn!("audio input: {e}"),
                None,
            )
            .context("open card audio input")?;

        let (ring_out, sh_out) = (ring.clone(), shared.clone());
        let mut primed = false;
        let mut gain = 0.0f32;
        let output_stream = output
            .build_output_stream(
                config,
                move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    // Thresholds follow the cycle sizes actually in use: the
                    // graph may run larger cycles than we asked for.
                    let need = out.len();
                    let chunk = sh_out.in_chunk.load(Ordering::Relaxed).max(need);
                    let mut r = ring_out.lock().unwrap();
                    // Start once a full callback's worth is queued; trim any
                    // build-up (clock drift, a scheduling hiccup) beyond two
                    // extra cycles back to half a cycle of slack.
                    if !primed && r.len() >= need {
                        primed = true;
                    }
                    if r.len() > need + chunk * 2 {
                        let extra = r.len() - (need + chunk / 2);
                        r.drain(..extra);
                        sh_out.drops.fetch_add(1, Ordering::Relaxed);
                    }
                    let fill = r.len();
                    let target = if sh_out.muted() { 0.0 } else { sh_out.volume().powi(2) };
                    let n = out.len().max(1) as f32;
                    let step = (target - gain) / n;
                    let mut short = false;
                    for o in out.iter_mut() {
                        let v = if primed {
                            r.pop_front().unwrap_or_else(|| {
                                short = true;
                                0.0
                            })
                        } else {
                            0.0
                        };
                        gain += step;
                        *o = v * gain;
                    }
                    gain = target;
                    if short {
                        primed = false;
                        sh_out.underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    drop(r);
                    // capture → callback, + queued samples, + callback → speaker
                    let ts = info.timestamp();
                    let out_lat = ts.playback.duration_since(ts.callback).as_micros() as u64;
                    let ring_us = (fill as u64 / 2) * 1_000_000 / RATE as u64;
                    let in_lat = sh_out.in_lat_us.load(Ordering::Relaxed);
                    let total = in_lat + ring_us + out_lat;
                    if log::log_enabled!(log::Level::Trace) {
                        log::trace!("audio lat: in {in_lat} us, ring {ring_us} us ({fill} samples, need {need}), out {out_lat} us");
                    }
                    let prev = sh_out.latency_us.load(Ordering::Relaxed);
                    let smooth = if prev == 0 { total } else { (prev * 15 + total) / 16 };
                    sh_out.latency_us.store(smooth, Ordering::Relaxed);
                    sh_out.latency_max_us.fetch_max(total, Ordering::Relaxed);
                },
                |e| log::warn!("audio output: {e}"),
                None,
            )
            .context("open audio output")?;
        input_stream.play().context("start audio input")?;
        output_stream.play().context("start audio output")?;

        let desc = format!(
            "{} → {} ({} frames/cycle = {:.1} ms)",
            name_of(&input),
            name_of(&output),
            q,
            q as f64 * 1000.0 / RATE as f64
        );
        log::info!("audio: {desc}");
        Ok(Audio { _input: input_stream, _output: output_stream, shared, desc })
    }

    pub fn summary(&self) -> String {
        let s = &self.shared;
        format!(
            "audio: {}; latency ≈ {:.1} ms (max {:.1}); {} underruns, {} trims; volume {:.0}%{}",
            self.desc,
            s.latency_us.load(Ordering::Relaxed) as f64 / 1000.0,
            s.latency_max_us.load(Ordering::Relaxed) as f64 / 1000.0,
            s.underruns.load(Ordering::Relaxed),
            s.drops.load(Ordering::Relaxed),
            s.volume() * 100.0,
            if s.muted() { " (muted)" } else { "" }
        )
    }
}
