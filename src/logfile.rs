//! Logging setup: everything goes to the terminal (when there is one) and
//! to `lookinglass.log` in `paths::state_dir()`, keeping the last three
//! runs (`lookinglass.1.log`, `.2.log`). On Windows, release builds have no
//! console window, so the file is where to look; started from a terminal,
//! they attach to it and print there as well.

use std::io::Write;

/// Log file writer plus stderr.
struct Tee(Option<std::fs::File>);

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(f) = &mut self.0 {
            let _ = f.write_all(buf);
        }
        let _ = std::io::stderr().write_all(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(f) = &mut self.0 {
            let _ = f.flush();
        }
        std::io::stderr().flush()
    }
}

fn open_log() -> Option<std::fs::File> {
    let dir = crate::paths::state_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let log = |n: u32| dir.join(if n == 0 { "lookinglass.log".to_string() } else { format!("lookinglass.{n}.log") });
    for n in (0..2).rev() {
        let _ = std::fs::rename(log(n), log(n + 1));
    }
    std::fs::File::create(log(0)).ok()
}

/// Call first, before anything prints (also `--help`).
pub fn attach_console() {
    #[cfg(windows)]
    attach_parent_console();
}

/// After argument parsing, so `--version` doesn't rotate the logs.
pub fn init() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu_core=warn,wgpu_hal=warn,naga=warn"))
        .format_timestamp_millis()
        .target(env_logger::Target::Pipe(Box::new(Tee(open_log()))))
        .init();
    // A panic in a windowless build would otherwise vanish.
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default(info);
    }));
}

/// Windows GUI-subsystem build started from a terminal without redirection:
/// it has no stdout/stderr, so attach to the terminal's console and point
/// both at it. When the output is piped (e.g. `| Select-String`), the pipe
/// handles are already there and are kept.
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_WRITE, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES};
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    use windows::core::w;
    unsafe {
        let has = |h| GetStdHandle(h).is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
        if has(STD_ERROR_HANDLE) || has(STD_OUTPUT_HANDLE) {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        if let Ok(h) = CreateFileW(w!("CONOUT$"), GENERIC_WRITE.0, FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
            let _ = SetStdHandle(STD_ERROR_HANDLE, h);
            // Start on a fresh line after the shell's prompt.
            println!();
        }
    }
}
