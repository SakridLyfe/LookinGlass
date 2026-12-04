//! One timebase for capture timestamps, render events and compositor
//! feedback. On Linux this is CLOCK_MONOTONIC, which V4L2 timestamps
//! (`V4L2_BUF_FLAG_TIMESTAMP_MONOTONIC`) and KWin's presentation-time
//! feedback both use. On Windows it is QueryPerformanceCounter, which
//! Media Foundation sample times and DXGI frame statistics are based on.

#[cfg(target_os = "linux")]
pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// QueryPerformanceCounter in ns. Media Foundation sample times (100 ns
/// units) and DXGI frame statistics count on the same clock.
#[cfg(windows)]
pub fn now_ns() -> u64 {
    let mut t = 0i64;
    let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    qpc_to_ns(t)
}

/// Raw QPC ticks to ns.
#[cfg(windows)]
pub fn qpc_to_ns(ticks: i64) -> u64 {
    use std::sync::OnceLock;
    static FREQ: OnceLock<u64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
        f.max(1) as u64
    });
    (ticks.max(0) as u128 * 1_000_000_000 / freq as u128) as u64
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn now_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}
