//! One timebase for capture timestamps, render events and compositor
//! feedback. On Linux this is CLOCK_MONOTONIC, which V4L2 timestamps
//! (`V4L2_BUF_FLAG_TIMESTAMP_MONOTONIC`) and KWin's presentation-time
//! feedback both use. On Windows it will be QueryPerformanceCounter, which
//! Media Foundation sample times and DXGI frame statistics are based on.

#[cfg(target_os = "linux")]
pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(not(target_os = "linux"))]
pub fn now_ns() -> u64 {
    // TODO(windows): QueryPerformanceCounter so MF sample times line up.
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}
