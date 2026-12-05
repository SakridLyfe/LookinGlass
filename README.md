# LookinGlass

A dedicated low-latency viewer for HDMI capture cards. It replaces an OBS
projector as the window you play consoles through. Built and measured
against an Elgato 4K60 Pro MK.2 (community `sc0710` driver) with a Nintendo
Switch 2 at 2560x1440p60.

Goals, in order: **smoothness** (every source frame on screen for exactly the
same time), then **latency**.

- Rust, `winit` + `wgpu`: native Wayland window and Vulkan on Linux;
  D3D12/Vulkan on Windows with the same code.
- Own V4L2 mmap streaming client. It never calls `S_FMT`, so it can run next
  to OBS as an extra client in the already-negotiated format.
- Frame-driven: each frame is uploaded and presented as soon as it is
  dequeued. No render tick, so no tick quantisation and no clock beating
  between a source clock and an app clock.
- BGR3 and YUYV, converted on the GPU (BT.601/709, full/limited range from
  `G_FMT`).
- Recovers from signal loss and mode changes by itself
  (`V4L2_EVENT_SOURCE_CHANGE` plus a DV-timings watchdog).
- Per-frame instrumentation, including real scanout times from Wayland
  `wp_presentation` feedback, and a p50/p99 summary on exit.

Runs on Linux and Windows. What works where: [PARITY.md](PARITY.md).
Installers (standard and portable) are planned: [PACKAGING.md](PACKAGING.md).

## Install (Linux)

```sh
./install.sh                 # build + install / update
./install.sh --uninstall
```

This installs, per user and with no root needed:
- `~/.local/bin/lookinglass`
- a **LookinGlass** entry in the app menu and KRunner, with an icon. Right-click
  it and choose *Open Windowed* for a window.
- the icon

The arguments are saved in `~/.config/lookinglass/launch-args`. With no menu
terminal, each run's exit summary goes to
`~/.local/state/lookinglass/last-run.txt`.

## Build and run

```sh
cargo build --release
./target/release/lookinglass                              # windowed, 1:1 when it fits
./target/release/lookinglass --fullscreen --monitor DP-6  # fullscreen + VRR (recommended)
```

A plain `cargo build` makes the **testing build**, "LookinGlass Testing".
It keeps its own settings and last-run summary
(`~/.config/lookinglass-testing`, `~/.local/state/lookinglass-testing`;
on Windows `%APPDATA%\LookinGlass Testing`,
`%LOCALAPPDATA%\LookinGlass Testing`) and its own window class
(`lookinglass-testing`). That way trying a change never touches the
installed app. On its first run it copies the installed app's settings and
control lists. Shaders and recordings are shared.

The normal app is built with `LOOKINGLASS_CHANNEL=stable`; `install.sh`
does that in `target/stable`, and so will the installers. `--version`
shows which build is which.

Options (`--help`):

| option | meaning |
|---|---|
| `--device PATH` | capture device (default: Devices menu choice, else `/dev/video0`) |
| `--fullscreen`, `--monitor NAME` | borderless fullscreen, on output `NAME` (e.g. `DP-6`) |
| `--present mailbox\|fifo\|relaxed\|immediate` | swapchain present mode (default `mailbox`) |
| `--latency N` | `desired_maximum_frame_latency` (default 1) |
| `--pace on\|off` | vblank-phase pacing on fixed-refresh outputs (default on, see below) |
| `--duration SECS` | quit after SECS (measurements) |
| `--csv PATH` | per-frame timings on exit |
| `--dump PATH.ppm` | save one GPU-converted frame (colour check) |
| `--restart-every SECS` | force capture renegotiation periodically (tests recovery) |
| `--warmup N` | frames left out of the summary (default 60) |
| `-V`, `--version` | version, git hash, and whether it's the testing build |

### Menus

Move the pointer to the left edge and the menu comes up there (like the volume
bar at the bottom). The same groups are available as a
**menu bar** across the top of the window: turn it on with **Settings ▸ Menu
bar** or by tapping **Alt**. It's remembered between launches, and hidden in
fullscreen. Groups are arranged by what you're adjusting: everyday controls
first, set-once preferences under Settings. Items marked † are saved per
source profile (each menu says which profile).

| group | contents |
|---|---|
| *(left menu, top)* / **Window** (menu bar) | **Fullscreen ▸** (click: this display · hover: pick a display) · **Windowed ▸** (click: previous size · hover: 480p · SD … 2160p · 4K UHD content sizes) · **Center window** (C) |
| **Picture** | *Scaling*†: Smooth · Sharp: FSR 1 (+ sharpness slider) · Pixel · **Shader preset ▸** · **HDR output**† · *Timing*†: **Prioritize low latency** / **Force A/V sync** |
| **Sound** | **Mute** (M) · **Volume** slider · **Output device ▸** (system default · devices) · **Audio buffer ▸**† (Standard 5.3 ms · Low 2.7 ms · Lowest 1.3 ms) |
| **Source** | **Source profile ▸** (pick / add / remove per-device profiles) · **Video device ▸** · **Audio device ▸** (capture card's audio, automatic · other inputs · no audio) · **Card format ▸** (BGR3 · full colour / YUYV · recordable) · **Restart capture** (R) |
| **Controls** | **Send to console** (Ctrl+I) · **Game ▸** (pick / add / remove) · **Key map** (K) · **Control settings…** (this game's mouse, stick, gyro and button settings) · **Measure stick response** · **Use keyboard and mouse** · **Controllers…** · **Console ▸** (connect / wake, pair, forget) |
| **Record** | start/stop recording (Alt+F9) · instant replay on/off · save replay (Alt+F10) · open recordings folder. The title shows a red timer while recording. |
| **Settings** | *Overlays*: **Performance overlay ▸** and **Controller overlay ▸** (Off · Compact · Text only · Graphs only · Full; P steps the performance one) · *Window*: **Menu bar** (Alt) · **On launch ▸** (remember last · fullscreen on main display · windowed on main display) · **Print stats to log** (S) |
| *(left menu, bottom)* | **Quit** (Q) |

- The menu bar takes its own rows above the picture, so content sizes stay
  exact (1:1). The window grows or shrinks by the bar's height when you
  toggle it.
- Only a lone Alt tap toggles the bar; Alt+F9 / Alt+F10 don't.
- Content sizes set the video area (not the window frame) to exactly that
  many pixels, using the source's aspect ratio. The entry matching the source
  is marked *(source, 1:1)*, and the current size is highlighted.
- **Devices** (Source ▸ Video device / Audio device, Sound ▸ Output device). Choices apply immediately and are
  remembered: `video_device`, `audio_input` (`auto` | `off` | device id) and
  `audio_output` (`default` | device id) in `settings.conf`.
  - Switching the video device restarts capture (and recording, if it was
    running) on the new device. Card audio follows it if *Audio device* is
    automatic.
  - Lists refresh in the background each time the menu comes up. Outputs'
    monitor sources and other apps' streams are left out.
  - `--device`, `--audio-input` and `--no-audio` on the command line still
    override the menu. If a saved video device has disappeared, LookinGlass
    falls back to `/dev/video0`.
- **Controller to console (experimental).** `./install.sh --service`
  installs `lookinglass-pad`, a system service that sends the DualSense to a
  Switch 2 as a Pro Controller 2 over this PC's Bluetooth adapter (pairing,
  wake on button press, gyro). Control it from the **Controls** menu: Send to
  console (Ctrl+I), Console ▸ (connect/wake, also Enter; pair, forget),
  Control settings… (mouse, stick, gyro and button layout of this game)
  and **Controllers…**, a separate window with player slots, battery and
  Identify. Keyboard and mouse can play too (Right Ctrl releases them), with
  every key changeable in the **key map**, shown over the picture (K; drag it
  by any bare part, set its transparency, works in fullscreen; a plain
  reference while you play) or in its own window. It shows what each button
  does in the game. **Add a game…** (in its game box) offers games with a
  built-in control list, names and suggested keys included, and takes any
  other name as a custom game. Click a name in the key map to write your own.
  Lists of your own go in `~/.config/lookinglass/controls/*.txt` (same format
  as [packaging/controls](packaging/controls), where the built-in ones are).
  All of these settings follow the game profile
  (Controls > Game). Plan and notes: [INPUT.md](INPUT.md).
- **Performance overlay** (P). A top-left panel covering the last ~5 s.
  Settings ▸ Performance overlay picks how much it shows, like Steam's
  overlay levels: *Compact* (one line: fps, video latency, A/V offset),
  *Text only*, *Graphs only* or *Full*; **P** steps through them. Each
  graph line has its own colour, and the words naming it share that colour.
  Settings ▸ Controller overlay does the same for a separate panel with the
  Switch 2 controller bridge's stats (tools/switch2_pair_test.py), shown
  while the bridge runs.
  - Numbers:
    - source format, display fps and mode (VRR / fixed refresh, paced)
    - capture → screen latency, p50/p99
    - LookinGlass's own share (dequeue → present)
    - frame-pacing sd and off-beat frames
    - dropped frames
    - audio latency and underruns
  - Graphs:
    - **Latency: video vs audio**, on one axis: the picture (capture → screen),
      the audio (estimated capture → speaker), LookinGlass's own share, and a
      ±20 ms "in sync" band around the picture.
    - An **A/V sync marker** at the right edge brackets the gap between
      picture and audio, labelled with the offset and coloured by verdict.
      The same verdict is in the *A/V sync* row:
      - green: in sync, within ±20 ms
      - amber: acceptable, within EBU R37 (audio ≤ 60 ms late / ≤ 40 ms early)
      - red: out of sync
    - On-screen frame interval against the source period.
  - Typical reading here: picture ~1.6 ms, audio ~59 ms, so audio trails by
    ~57 ms (amber). Most of that is the sc0710's 21 ms audio chunks; see
    Audio. Fixing it would mean delaying the picture to meet the audio,
    which trades away latency.
  - Cost: ~0.1 ms per frame while shown (measured: 0.69 vs 0.60 ms p50,
    no judder), nothing when hidden.
  - It measures everything from the capture card onward. Controller → console
    latency happens inside the Switch and can't be seen from the PC; that
    needs a camera or light sensor.
- **No black bars in windowed mode.** Wayland doesn't let apps lock a
  window's aspect ratio. So after any windowed resize settles (a drag, a
  restore, a toggle, a launch at an old size), LookinGlass sets the height
  so the picture area matches the source exactly (16:9 for 1440p), plus the
  menu bar if shown. It keeps your width, or fits the display's height if
  that would be too tall. Maximized windows are left alone. The saved
  window size is always width × aspect-correct height.
- **Centred windows.** Whenever LookinGlass opens a window, leaves
  fullscreen or changes the content size, it centres the window on its
  display. Centring is content-first: the video area sits in the middle and
  the title bar sticks out above it. A window too big for the display shrinks
  to fit, keeping its aspect. On KDE this goes through the same one-shot
  KWin script as display placement.
- Moving between displays while already fullscreen works, but compositors
  ignore an output change on a fullscreen window. So LookinGlass leaves
  fullscreen and re-enters on the target (one ~2 ms blink).
- Double-clicking the video toggles fullscreen.
- **On launch** (Settings ▸). Default: fullscreen on main display.
  - The *main display* is KDE's primary output (priority 1 in Display
    Settings; `kscreen-doctor -o`), or the OS primary display elsewhere.
  - *Remember* restores the display, fullscreen or windowed, and the window
    size from the last exit.
  - Wayland doesn't let apps place their own windows, and KWin puts a window
    back in its original spot when it leaves fullscreen. So a windowed start
    on a particular display asks KWin to move it, using a one-shot KWin
    script loaded over D-Bus (`src/place.rs`). On Windows the window is
    positioned at creation.
  - Command-line flags (`--fullscreen`, `--monitor`) override the setting.
- In fullscreen the cursor hides after 2 s idle.
- The menu is drawn with egui on the same GPU. It costs nothing while closed,
  and about 0.1 ms per frame while open.

Keys: **P** performance overlay, **C** centre window, **F11**/**F** toggle fullscreen, **Esc** leave fullscreen, **Q** quit,
**R** restart capture, **S** print stats so far.

`LOOKINGLASS_BUFFERS=N` changes the V4L2 buffer count (default 4).
`LOOKINGLASS_TEST_INPUT="secs kind x y; ..."` (kind `r`/`l`/`m`: right
click, left click, move; positions in points) scripts pointer input, to test
the menu without a mouse.
`RUST_LOG=debug` shows pacing decisions.

## How it works

```
capture thread (V4L2)                 main thread (winit event loop)
 poll(fd, eventfd)                     UserEvent::Frame
 DQBUF all ready, keep newest   ──►    mailbox.take()
 mailbox.publish(frame) ─ wake ─►      write_texture (raw bytes, R8Uint)   ~0.43 ms
 QBUF buffers the renderer             drop frame ─► buffer back to driver
   handed back (eventfd)               convert pass (BGR/YUYV → RGBA8)
 SOURCE_CHANGE / watchdog              blit pass (1:1 nearest or fit bilinear)
   → STREAMOFF, unmap, REQBUFS 0,      [phase-pacing hold, fixed refresh only]
     G_FMT, REQBUFS, mmap, STREAMON    wp_presentation.feedback + present
```

- **Capture** (`src/capture/`). The platform-neutral `CaptureSource` trait
  feeds a single-slot "latest frame wins" `Mailbox`. `v4l2.rs` is the Linux
  backend. `mf.rs` is the Windows Media Foundation stub, with the plan
  written up in its header. Struct layouts and ioctl numbers were checked
  against `<linux/videodev2.h>` and are asserted at compile time.
- **Renegotiation**. The sc0710 driver keeps per-client vb2 queues. Format
  is device-wide and `S_FMT` is refused while any client holds buffers, and
  each client is locked to the size it had at `STREAMON`. So the viewer just
  restarts its own stream with whatever `G_FMT` now reports. A
  `QUERY_DV_TIMINGS` watchdog (every 0.5 s) and a "no frames for 3 s"
  watchdog cover missed events.
- **Render** (`src/render.rs`, `*.wgsl`). The raw bytes are uploaded as an
  `R8Uint` texture `stride` wide. The convert pass writes RGBA8 at source
  size. The blit pass draws it 1:1 with nearest sampling when the window
  matches the source, otherwise aspect-correct and bilinear. The swapchain
  is non-sRGB, so gamma-encoded capture data passes straight through.
- **Feedback** (`src/feedback/`). The viewer attaches to winit's
  `wl_display` as a foreign connection with its own queue and wraps the
  window's `wl_surface`. It calls `wp_presentation.feedback` right before
  each `vkQueuePresentKHR`. KWin reports `CLOCK_MONOTONIC`, the same clock
  as V4L2 buffer timestamps, so driver timestamp → on screen is one
  subtraction.
- **Phase pacing** (`src/pacing.rs`). This applies only on fixed-refresh
  outputs where the refresh rate is an integer multiple of the source rate
  (60 → 60/120/240 Hz). There, the source drifts slowly in phase against
  the compositor's latch deadline. Near that deadline, ±0.1 ms of noise
  makes consecutive frames alternately catch or miss a refresh (12.5/20.8 ms
  instead of 16.7 ms).
  - The pacer learns the vblank grid and the deadline from feedback.
  - It holds frames that would present inside the ambiguous zone until just
    after the vblank, so they land where a miss would have put them anyway.
  - Hysteresis keeps it on one side of the deadline.
  - VRR is detected automatically. A fixed-refresh display can never show a
    frame before the next predicted vblank; under VRR that happens all the
    time. When it does, pacing switches itself off.
  - Deadline learning uses percentiles, so a one-off compositor stall can't
    widen the hold zone. It pauses if no clean boundary emerges.

## Measurements (2026-11-29)

Setup: Ryzen 7 9850X3D, RTX 5080 (NVIDIA 620.73.04, Vulkan), KDE Plasma
Wayland. Source is Switch 2 2560x1440 BGR3 at 60.000 Hz. Times are from the
driver's capture timestamp, in ms. "On screen" is KWin's hardware-clock
scanout time (feedback flags `vsync|hw_clock|hw_completion`).

**App pipeline (every mode):** driver ts → dequeue 0.006 p50 / 0.02 p99.
Dequeue → present submitted 0.55 p50 / 0.63–0.82 p99 (0.43 of that is the
11 MB upload). No frames were superseded or dropped, and there were no
sequence gaps.

| mode | driver ts → on screen p50 / p99 / max | on-screen interval sd | judder (intervals off by > 2 ms) |
|---|---|---|---|
| **Fullscreen DP-6, 4K 240 Hz, VRR Automatic** | **1.24 / 1.35 / 1.44** | **0.047 ms** | **0 / 838** |
| Fullscreen DP-5, 1080p 240 Hz fixed, pacing off (90 s) | 6.89 / 9.08 / 11.04 | 0.400 ms | 48 / 5338 |
| Fullscreen DP-5, 1080p 240 Hz fixed, pacing on (90 s) | 7.96 / 9.78 / 9.95 | 0.153 ms | 7 / 5338 |
| Windowed 2560x1440 on 240 Hz, no VRR, before pacing existed | 4.98 / 9.15 / 9.25 | 2.67 ms | 344 / 838 |
| Windowed on HDMI-A-2 at 144 Hz | 6.09 / 8.97 / 8.99 | 3.40 ms | inherent: 144/60 = 2.4, cadence 13.9/20.8 |

Notes:
- **With VRR fullscreen, KWin flips each frame 0.68 ms after present**, so
  the display runs at exactly the Switch's 60 Hz with no quantisation at
  all. This is the mode to play in.
- On fixed refresh, KWin adds one refresh of pipeline: a present is shown at
  the vblank after next. The miss boundary is only ~0.2–0.3 ms before
  vblank, and the source/display phase sweeps through a full 4.17 ms cycle
  about every 38 s. How much judder you get depends on where that phase
  sits. Across 90 s runs on DP-5:
  - unpaced: 48 and 179 blips
  - paced: 7, 25 and 97 blips, for +0.6–0.9 ms mean latency

  Use `--pace off` if you prefer the latency.
- An early pacing version wrongly held frames under VRR (1–3 ms holds, a few
  blips per 20 s). It is fixed: VRR runs now report `phase pacing: idle
  (VRR …)` with 0 frames held.
- Wayland gives clients no control over window placement. Windowed runs
  landed on whichever output KWin chose, so one landed on the 144 Hz
  monitor. Avoid non-multiple refresh rates for a 60 Hz source.

### Compared with OBS

The previous setup was OBS 33 (XWayland) with the canvas at 4K@240 and a
Source projector fullscreen on DP-5. It was measured earlier with the same
driver, which delivers 59.997 fps with 0.1 ms interval jitter and a 0.012 ms
kernel → userspace lag. OBS's render tick adds:

| | OBS projector | LookinGlass |
|---|---|---|
| wait for the app's render clock | 0–4.17 ms (tick at 240 fps, mean ≈ 2.08) | none: presents on dequeue |
| dequeue → present submitted | tick wait + OBS render | 0.55 p50 / ≤ 0.86 p99 |
| frame cadence before the compositor | 60 Hz sampled by a 240 Hz tick (beats) | exact source cadence |
| compositor path | XWayland → KWin, fixed 240 Hz on DP-5 | native Wayland; VRR on DP-6 |
| driver → on screen | not measured end to end (no feedback in OBS); ≥ tick + compositor ≈ 2–4 ms more than the fixed-refresh rows above | **1.24 ms p50 with VRR** |

The OBS column is derived from the earlier measurements of its 240 fps tick,
not from an end-to-end scanout trace. OBS doesn't expose presentation
feedback, so the comparison is as fair as it can be without photon timing.

## Recovery

- Forced renegotiation (`--restart-every 4`, 4 restarts in 20 s): each
  restart completes in ~6 ms (STREAMOFF → … → STREAMON) and costs at most
  one frame.
- Real signal loss and mode changes go through the same path, triggered by
  `V4L2_EVENT_SOURCE_CHANGE` or the DV-timings watchdog.
- **Verified 2026-11-29 with a real signal loss.** The Switch went to sleep
  from inactivity during a session, and the picture came back by itself when
  it woke. A resolution change (dock/undock) has not been tried yet. The log
  shows `V4L2_EVENT_SOURCE_CHANGE` → `renegotiating` → `streaming WxH`.

## Audio

LookinGlass plays the console's audio itself, like a native game. It reads
the capture card's audio input and plays it to your default output. In the
mixer it shows up as its own app (*lookinglass*), and it goes silent when the
window closes.

- **Volume bar.** Point at the bottom centre of the video and a bar appears
  with a mute button, a volume slider and the level. It stays while the
  pointer is over that area (or you're dragging the slider) and hides when
  you move away. Dragging the slider unmutes. Changing the volume with the
  wheel or keys flashes the bar for ~1 s as feedback.
- **Mouse wheel**, **Up/Down**: volume ±5 %. **M**: mute.
- **Saved.** Volume and mute are kept in `~/.config/lookinglass/settings.conf`.
- **Engine.** cpal: the native PipeWire backend on Linux, WASAPI on Windows.
  - LookinGlass asks PipeWire for 256-frame cycles (5.3 ms; change with
    `--audio-quantum`). The input and output streams are grouped so they run
    in the same cycle.
  - A small buffer absorbs clock drift between the card and your output: it
    trims build-up and counts underruns. The exit summary reports estimated
    latency, underruns and trims.
- **Options:** `--no-audio` turns it off; `--audio-input NAME` picks another
  input (it matches the card by name by default).
- **Audio buffer** (Sound menu, remembered; `--audio-quantum` overrides).
  This sets the PipeWire cycle LookinGlass asks for, which sets its own
  buffer and the output side's buffering:

  | buffer | est. audio delay | underruns |
  |---|---|---|
  | Standard, 256 frames (5.3 ms) | 58.7 ms | 0 / 20 s |
  | **Low, 128 frames (2.7 ms), default** | **45.3 ms** | 0 / 2×60 s, 1 / 90 s |
  | Lowest, 64 frames (1.3 ms) | 38.7 ms | 7 / 20 s (crackles) |

  The floor is the capture card. The sc0710 moves audio in fixed 16 KB DMA
  transfers (`DMA_AUDIO_TRANSFER_SIZE`), i.e. 1,024-frame (21.3 ms) chunks,
  and PipeWire needs about one chunk buffered to play smoothly between
  them. So ~21–24 ms of the delay is hardware and can't be tuned away. The
  rest is the output device; USB headsets add their own buffering.
- **A/V mode** (Audio menu, remembered):
  - **Prioritize low latency** (default): each frame is shown the moment it
    arrives. The audio trails the picture by the audio path's delay
    (~57 ms here).
  - **Force A/V sync**: frames are kept on the GPU (a ring of up to 16) and
    each is presented at *capture time + audio latency − display latency*,
    so picture and sound arrive together. The delay follows the audio
    estimate by at most 0.25 ms per frame, so the picture never jumps.
  - Measured on DP-6, VRR fullscreen:

    | mode | picture | audio | gap | frame interval sd |
    |---|---|---|---|---|
    | low latency | 1.53 ms | 58.7 ms | 57 ms | 0.195 ms |
    | A/V sync | 58.35 ms | 59.0 ms | **0.6 ms** | 0.208 ms |
- **`switch2-audio`.** The old PipeWire loopback service also plays the card,
  so with both running you hear the audio twice. LookinGlass detects this and
  shows a warning in the bar. It also forces PipeWire's whole graph to
  1024-frame (21 ms) cycles, which triples LookinGlass's audio latency. Turn
  it off:
  `systemctl --user disable --now switch2-audio`
- **Measured** (2026-11-29, `switch2-audio` off, PipeWire 1.6, output on a
  USB headset): estimated capture → speaker latency ≈ **51 ms**, with
  0 underruns, 0 trims and 0 errors on the card input. With the old loopback
  running, the same estimate was ≈ 123 ms. The breakdown:
  - ≈ 32 ms on the card side. The sc0710 delivers audio in DMA chunks of
    about 1,021 frames (≈ 21 ms each, 47/s), so PipeWire needs 1,024 frames
    of period and headroom on that input. Smaller values would drop out.
    That's a hardware floor.
  - ≈ 5 ms in the buffer: one 256-frame cycle.
  - ≈ 13 ms on the output device.

  Video reaches the screen ≈ 1.3 ms after capture, so audio trails the
  picture by ~50 ms, about the same as many TVs' audio path.
- **Driver setting.** The sc0710 option `keep_audio_alive=1`
  (`/etc/modprobe.d/sc0710-audio.conf`) keeps the card's audio running
  independently of video. That fixed a looping-audio artefact with the old
  loopback, and it's harmless with in-app audio.

## Scaling

**Picture ▸ Scaling** (per source profile):

| mode | what | when |
|---|---|---|
| Smooth (default) | bilinear; exact 1:1 copy when the window matches | soft, no artefacts |
| **Sharp: FSR 1** | AMD FidelityFX Super Resolution 1, written in WGSL from the published algorithm. EASU (edge-adaptive 12-tap upscale, de-ringed) + RCAS (contrast-adaptive sharpening, Sharpness slider) | enlarging, e.g. 1440p on the 4K DP-6 |
| Pixel | nearest neighbour | retro / pixel-art sources |
| **Shader preset** | any RetroArch slang preset, run by librashader (wgpu runtime) | upscalers, CRT looks, pixel-art scalers |

- FSR works on a single frame, so it needs no motion vectors. It runs only
  when the picture is enlarged; at 1:1 or when shrinking it falls back to
  the normal path. The overlay's *Scaling* row says which is in effect.
- Cost on an RTX 5080 (1440p → 4K): about **+0.2 ms** capture → screen
  (1.45 → 1.67 ms median), no change in smoothness.
- Visibly crisper edges than bilinear on the same frozen frame, with no
  visible ringing.
### Shaders (RetroArch slang presets)

Fetch the libretro `slang-shaders` collection (~2,600 presets, ~130 MB,
mostly GPL; kept outside this repo) and pick one under **Picture ▸
Shader preset** (quick list, or *Browse all* by category):

```sh
./install.sh --with-shaders      # into ~/.local/share/lookinglass/slang-shaders (re-run to update)
```

Measured at 1440p → 4K on an RTX 5080, DP-6 VRR (extra capture → screen
over Smooth's ~1.45 ms; all stayed at 60 fps):

| preset | extra | notes |
|---|---|---|
| NIS (NVIDIA Image Scaling) | +0.4 ms | similar to FSR 1 |
| CRT: Guest Advanced | +1 ms | CRT look for retro consoles |
| ArtCNN C4F16 (neural, 2×) | +6 ms | slightly cleaner curves than FSR; costs a lot |
| ArtCNN C4F32 | ~+100 ms | too heavy at 1440p input; not in the quick list |

On the same frozen frame, FSR 1, NIS and ArtCNN are all clearly crisper
than Smooth. At this 1.5× ratio ArtCNN's advantage over FSR/NIS is small, so
FSR 1 or NIS is the better trade for play. Shaders expect SDR input; with HDR
output on, colours may look off. Presets compile on first use (~0.1–1 s)
and are cached.

- DLSS, FSR 2/3 and XeSS need the game's motion vectors and depth, which a
  video feed doesn't have. A possible later addition is AI video upscaling
  (NVIDIA RTX Video SDK on Windows, Maxine on Linux).

## Source profiles

Several devices behind an HDMI switch can each have their own settings:
**Source ▸ Source profile**. Pick one, or type a name (e.g. "PS5") and press
Add.
- **Per profile:** scaling and sharpness, HDR output, A/V mode, audio
  buffer.
- **Default** keeps the plain settings; a new profile starts from Default's
  values until you change something.
- The active profile is shown in the window title, the menu and the
  performance overlay.
- The card's driver doesn't read HDMI source-identification InfoFrames, so
  LookinGlass can't tell which device is active. You pick the profile when
  you switch inputs.

## HDR from the console

With **Picture ▸ HDR output** on (default, remembered), an HDR10 console signal
is shown as **real HDR**:

1. While LookinGlass runs, it switches the sc0710 driver to **HDR10
   passthrough** (`hw_tonemap=0`, `sw_tonemap=0`). On exit it restores the
   driver's previous mode, so OBS and recordings get SDR again.
2. The source is detected as HDR10 (V4L2 colorspace BT.2020, transfer
   SMPTE 2084, limited range), and the PQ values go straight to an
   **`Rgb10a2Unorm` swapchain in BT.2100 PQ** (HDR10). KWin presents it in
   HDR on an HDR output (DP-6). On an SDR output (DP-5) KWin tonemaps it.
3. Menus and overlays are rendered separately and converted to PQ at SDR
   reference white (203 nits), so they look normal in HDR.
4. If the swapchain can't do HDR10, LookinGlass tonemaps on the GPU
   instead. Luminance up to 75 % of white is left untouched and highlights
   roll off to 1,000 nits, with white at 140 nits. That matches the card's
   own converter in mid-tones (median luma 58 vs 60 on the same frame) and
   keeps more highlight detail.

Measured with Switch 2 HDR on DP-6 (VRR fullscreen): output HDR10,
**1.69 ms** capture → screen, 60.000 fps, 2 off-beat frames in 20 s, the
same as SDR. DP-5 (SDR): KWin tonemaps, 8.6 ms, as before.

**One-time permission.** The driver switches are root-only. Install the
rule, which gives the `wheel` group write access whenever the module
loads, and apply it once now:

```sh
sudo install -m644 packaging/99-lookinglass-hdr.rules /etc/udev/rules.d/
sudo sh -c 'chgrp wheel /sys/module/sc0710/parameters/{hw,sw}_tonemap && chmod g+w /sys/module/sc0710/parameters/{hw,sw}_tonemap'
```

Without it, Picture ▸ HDR output explains what's missing and LookinGlass stays
in SDR.

**Limits.**
- The driver only delivers 8-bit pixels (BGR24/YUYV), although the card
  receives 10-bit. The HDR is real (brightness, BT.2020 colour), but smooth
  gradients can band slightly. 10-bit capture would need new FPGA formats
  in the driver.
- Without HDR output (or for OBS/recording), keep the card's hardware
  tonemap on. The driver's CPU tonemap (its default) only manages
  **19 fps**:

  | driver setting | where | measured (1440p60 HDR) |
  |---|---|---|
  | `sw_tonemap=1` (driver default) | CPU, per frame | 19 fps |
  | `hw_tonemap=1` | the card's chip (Elgato's Windows "HDR to SDR") | 60.000 fps |

  ```sh
  echo "options sc0710 hw_tonemap=1" | sudo tee /etc/modprobe.d/sc0710-hdr.conf
  ```

## Recording (Linux)

LookinGlass records with
[GPU Screen Recorder](https://git.dec05eba.com/gpu-screen-recorder/about/),
reading **the capture card itself** next to the viewer. Recordings are the
console's own frames at native resolution (2560×1440 HEVC, 60 fps), with the
card's own audio (AAC). There's no upscaling, cursor, menu or notifications
in them.

| action | menu | key (window focused) |
|---|---|---|
| start / stop recording | Recording ▸ Start/Stop recording | **Alt+F9** |
| instant replay on / off | Recording ▸ Turn instant replay on/off | |
| save the last N seconds | Recording ▸ Save replay | **Alt+F10** |
| open the folder | Recording ▸ Open recordings folder | |

- **Files** go to `~/Videos/LookinGlass/`:
  - `LookinGlass_<date>.mp4`: plain recordings
  - `Replay_<date>.mp4`: saved replays
  - `Video_<date>.mp4`: recordings started while instant replay is on
- **Pop-ups** use `gsr-notify`, the same ShadowPlay-style ones gsr-ui uses.
- **Instant replay** keeps the last `--replay-secs` seconds (default 60) in
  RAM. A regular recording can run at the same time: one GSR process does
  both.
- **Why the card switches to YUYV.** GSR's V4L2 input only reads YUYV, and the
  card's format is shared by every app using it. So starting a recording or
  replay switches the card from BGR3 to YUYV automatically, in ~6 ms with no
  visible interruption.
  - The viewer then shows 4:2:2 colour: slightly softer fine coloured edges,
    hard to see in motion. Recordings lose nothing, since they're 4:2:0
    either way.
  - **Card format ▸ BGR3** switches back once you're done recording.
  - The card keeps whichever format it was last set to, even after
    LookinGlass closes. `--pixel-format yuyv|bgr3` sets it at launch.
  - If another app (OBS) is streaming the card in BGR3, the switch is
    refused. The menu and a pop-up say why, and nothing starts.
- **Robustness.** If GSR exits unexpectedly, LookinGlass restarts it into a
  new file, backing off 2, 4, 8… s. If the source changes resolution, the
  recording is stopped (saved) and restarted at the new size. LookinGlass's
  own capture restarts don't disturb a running recording.
- **Audio** comes from the card's own input
  (`alsa_input.pci-0000_03_00.0.stereo-fallback`, found automatically by
  card name), independent of `switch2-audio`. Override it with
  `--record-audio NAME`, or `none` for no audio.

Measured (2026-11-29):
- 8 s recording: 2560×1440 HEVC, 59.96 fps, AAC 48 kHz stereo.
- Replays of 10.7 s (saved early) and 20.7 s (full 20 s buffer).
- 8.0 s recording made during replay: exactly 480 frames.
- Recording survived three viewer capture restarts.
- After `kill -9` of GSR it auto-restarted in 2 s.
- Viewing while recording, fullscreen VRR on DP-6: driver → screen
  1.28 ms p50 / 1.57 ms p99, interval sd 0.20 ms, 2 blips in 33 s (within
  run-to-run noise).

## Coexisting with OBS

The viewer only changes the card's format when you ask (Card format ▸, or
starting a recording). Otherwise it streams whatever is negotiated, so it is
safe to run while OBS holds the device. The driver refuses a format change
while another app streams a different format.
- If OBS was started on YUYV, the viewer shows YUYV, converted on the GPU.
- If you leave the card in YUYV, OBS (set to BGR3) can switch it back only
  when nothing else is using the card.

Audio for live play is handled by the `switch2-audio` PipeWire loopback.

## Windows (2026-12-03)

**Install:** `packaging\windowsuild.ps1` makes the normal app's
installer (`target\dist\LookinGlass-<version>-setup.exe`). It offers a
standard install (Start menu, uninstaller, no admin prompt) or a portable
one. It also makes a portable zip. It needs Inno Setup 6
(`winget install JRSoftware.InnoSetup`). Unattended:
`setup.exe /VERYSILENT` (Standard), adding `/PORTABLE=1 /DIR="…"` for
Portable, or `/ALLUSERS` for Program Files. Settings are in `%APPDATA%\LookinGlass`;
the portable copy keeps them in its `LookinGlass-data` folder instead.
Release builds open no console window and log to
`%LOCALAPPDATA%\LookinGlass\lookinglass.log`.

**Testing build:** `testing.cmd` builds this checkout and adds a
**LookinGlass Testing** Start-menu entry (`-Desktop` for a desktop
shortcut, `-Run` to start it, `-Remove`). It has an orange "T" on its
icon and its own settings and log in `LookinGlass Testing` folders.
(Linux: `./install.sh --testing`.)

Setup steps and the remaining task list are in [WINDOWS.md](WINDOWS.md).
Capture (Media Foundation), the QPC clock and presentation feedback (DXGI
frame statistics on the DX12 backend) work; NV12 isn't needed, since the
card starts in YUY2. Recording isn't ported yet, and `lookinglass-pad` is
Linux-only.

Setup: same PC as above, Windows 11, RTX 5080 (DX12, driver 621.40), Elgato
4K60 Pro MK.2 Windows driver. Source is 1920x1080 YUY2 at 59.940 Hz. Times
are from the Media Foundation sample time (QPC), in ms.

**App pipeline:** driver ts → dequeue 0.20 p50 / 0.23 p99 (Media
Foundation's delivery, vs 0.006 on Linux). Dequeue → present done 0.70 p50
/ 0.90 p99. No frames superseded, no sequence (timestamp) gaps.

| mode | driver ts → on screen p50 / p99 / max | on-screen interval sd | judder (intervals off by > 2 ms) |
|---|---|---|---|
| **Fullscreen DISPLAY2, 4K 240 Hz, G-Sync (90 s)** | **0.90 / 1.11 / 1.84 (lower bound)** | **0.63 ms** | **23 / 5331** |
| Windowed 1920x1080 on DISPLAY2, G-Sync windowed (60 s) | 1.01 / 1.42 / 1.85 (lower bound) | 0.71 ms | 31 / 3501 |
| Fullscreen DISPLAY1, 240 Hz fixed, pacing off, run 1 (90 s) | 2.64 / 5.36 / 5.73 | 2.04 ms | 1279 / 5334 |
| … pacing off, run 2 | 2.36 / 5.93 / 6.66 | 1.70 ms | 886 / 5340 |
| … pacing off, run 3 | 4.00 / 4.84 / 4.92 | 0.001 ms | 0 / 5340 |
| … pacing on, run 1 (driver hiccup at ~35 s: 12 gaps) | 3.08 / 4.49 / 5.39 | 1.20 ms | 165 / 5373 |
| … pacing on, run 2 (before the VRR-latch fix: held 205, then wrongly "VRR") | 4.76 / 6.08 / 6.59 | 2.79 ms | 2393 / 5339 |
| … pacing on, run 3 (after the fix; nothing to pace) | 3.43 / 4.26 / 6.14 | 0.114 ms | 4 / 5340 |

Notes:
- **Under G-Sync, "on screen" is a lower bound.** DXGI reports the QPC time
  at which the vblank started. Under VRR the panel waits in that vblank
  until the flip arrives, so the reported time is before the present.
  Those frames are stamped when the present returned (feedback flags 0x1
  instead of 0x3). That these runs really are VRR is shown independently
  by the vblank counter: 1.2 refreshes per shown frame, against exactly 4
  at a fixed 240 Hz. PresentMon (elevated) can confirm the real flip time.
- **The on-screen jitter comes from the driver, not the app.** The Windows
  driver delivers frames with sd 0.62 ms (p1 15.1 / p99 18.1 ms), against
  ~0.1 ms for sc0710 on Linux. VRR shows each frame as it arrives, so the
  screen inherits that spread (sd 0.63). Smoothing it would mean holding
  frames, trading latency for evenness.
- **Fixed refresh (G-Sync off)** gives exact on-screen times (flags 0x3:
  the vblank counter steps exactly 4 per frame). Windows fullscreen has no
  compositor, so a present is shown at the very next vblank: 2.4–4.0 ms
  p50, about 3–4 ms less than KWin's fixed-refresh rows above.
- **Fixed-refresh judder depends on phase, not on the mode.** The Switch
  really sends 60.000 Hz (the card's type says 59.94), so its phase against
  the 240 Hz grid drifts very slowly and each 90 s run sits at one phase.
  Near the latch boundary the driver's ±1.5 ms delivery jitter makes frames
  alternate between refreshes (hundreds to thousands of 12.5/20.8 ms
  pairs). Away from it there is no judder at all, paced or not.
- The pacer wrongly latched "VRR" on Windows' fixed refresh: with no
  compositor, a flip can come right after the present and look like VRR.
  DXGI feedback now marks frames it knows flipped on the fixed grid
  (`FLAG_ON_GRID`), and the pacer then skips its VRR guesses. Whether
  pacing helps in a bad-phase run on Windows is not yet measured: the one
  run after the fix happened to sit at a good phase.
- G-Sync also covers the windowed run (enabled for "windowed and full
  screen mode"), so windowed is VRR too and only ~0.1 ms slower.
- **Audio** (WASAPI shared mode via cpal; the card's endpoint is found
  automatically) is **at least 61 ms** from card to headset (Logitech G935,
  USB): input ≥ 10 ms (one packet; the Elgato driver gives no capture
  timestamps, so this part is a floor), ring 10–30 ms, output 32 ms
  (WASAPI's queued audio plus engine latency). Both the Elgato input and
  the G935 run a fixed 10 ms shared-mode period (`IAudioClient3` min = max
  = 480 frames), so the 128-frame request is ignored and low-latency shared
  mode isn't available. Only exclusive mode (3 ms minimum period) would go
  much lower, and it isn't usable here: opening the card's audio endpoint
  in WASAPI exclusive mode (event-driven, 3 ms period, own code) crashed
  Windows with `PAGE_FAULT_IN_NONPAGED_AREA` in Elgato's `SC0710.X64.SYS`
  (driver 1.1.0.195, 2021). That driver also crashed the machine several
  times the same night without LookinGlass running, so it's unstable on
  its own; the exclusive code was removed and audio stays in shared mode.

## Layout

```
src/main.rs           args, winit app, frame-driven loop, keys
src/capture/mod.rs    CaptureSource trait, Frame, Mailbox, counters
src/capture/v4l2.rs   Linux backend
src/capture/mf.rs     Windows backend (Media Foundation)
src/render.rs         wgpu renderer
src/common.wgsl, convert.wgsl, blit.wgsl
src/feedback/         wp_presentation (Linux), stub elsewhere
src/pacing.rs         vblank-phase pacing
src/overlay.rs        menus, volume bar, overlays (egui)
src/record.rs         recording / instant replay via gpu-screen-recorder (Linux)
src/audio.rs          game audio: card input -> default output, volume/mute (cpal)
src/settings.rs       persisted settings (volume, mute)
src/stats.rs          per-frame records, summary, CSV
src/clock.rs          shared monotonic timebase
packaging/            .desktop template, icon, service unit, game control lists
install.sh            per-user install / update / uninstall
```

## License

LookinGlass is licensed under either of [Apache License 2.0](LICENSE-APACHE)
or [MIT](LICENSE-MIT), at your option. Contributions are taken under the same
terms.

## Credits

LookinGlass builds on other people's published work:

- **Switch 2 controller protocol** (pairing handshake, GATT layout, bring-up
  replies, stick calibration data): ndeadly's
  [switch2_controller_research](https://github.com/ndeadly/switch2_controller_research),
  the [espp](https://github.com/esp-cpp/espp) `switch2_pro` component (MIT) and
  [zhantss/ESP32-BLE5-NSController-Emulator](https://github.com/zhantss/ESP32-BLE5-NSController-Emulator)
  (MIT). Re-implemented here.
- **Motion (gyro)**: the 30-byte motion format, quaternion packing and timing
  follow [notsosaelin/PicoSwitch2](https://github.com/notsosaelin/PicoSwitch2)
  (Apache-2.0), re-implemented here. Its notes also showed that the console
  doesn't check a controller's serial, so LookinGlass makes its own from the
  PC's Bluetooth address instead of reusing a real controller's.
- **Upscaler**: written from AMD's published
  [FidelityFX Super Resolution 1.0](https://github.com/GPUOpen-Effects/FidelityFX-FSR)
  algorithm (MIT).
- **Shader presets**: run by [librashader](https://github.com/SnowflakePowered/librashader)
  (MPL-2.0). The libretro [slang-shaders](https://github.com/libretro/slang-shaders)
  (GPL) are not included; `./install.sh --with-shaders` downloads them
  separately.
- **Game control lists** (`packaging/controls/`): button names gathered from
  the guides and wikis named at the top of each file, written in our own
  words. Game and console names are trademarks of their owners; LookinGlass
  isn't affiliated with or endorsed by Nintendo.
- Rust libraries listed in `Cargo.lock`, under their own (MIT, Apache-2.0,
  MPL-2.0 and similar) licenses.
