//! Build channel and the directories LookinGlass uses.
//!
//! Two channels, chosen at build time (see build.rs):
//! - **stable**, `LOOKINGLASS_CHANNEL=stable`: the normal app that
//!   installers and install.sh ship.
//! - **testing**, every other build (a plain `cargo build`): named
//!   "LookinGlass Testing", with its own settings and last-run summary, so
//!   trying a change never touches the installed app's settings. Its first
//!   run starts from a copy of the normal app's settings.
//!
//! Shaders and recordings are shared by both: they're content, not state.
//!
//! | what | Linux | Windows |
//! |---|---|---|
//! | settings, own control lists | `$XDG_CONFIG_HOME/<id>` | `%APPDATA%\<name>` |
//! | last-run summary | `$XDG_STATE_HOME/<id>` | `%LOCALAPPDATA%\<name>` |
//! | shaders (shared) | `$XDG_DATA_HOME/lookinglass` | `%LOCALAPPDATA%\LookinGlass` |
//! | recordings (shared) | `~/Videos/LookinGlass` | `%USERPROFILE%\Videos\LookinGlass` |
//!
//! id/name: `lookinglass` / `LookinGlass` (stable), `lookinglass-testing` /
//! `LookinGlass Testing` (testing).

use std::path::PathBuf;

#[cfg(lg_stable)]
pub const TESTING: bool = false;
#[cfg(not(lg_stable))]
pub const TESTING: bool = true;

/// Display name: window titles, Windows folders.
pub const APP_NAME: &str = if TESTING { "LookinGlass Testing" } else { "LookinGlass" };
/// Linux app id / window class and folder name.
pub const APP_ID: &str = if TESTING { "lookinglass-testing" } else { "lookinglass" };

const STABLE_NAME: &str = "LookinGlass";
const STABLE_ID: &str = "lookinglass";

/// "0.1.0 testing (abc1234)" / "0.1.0 (abc1234)".
pub fn build_desc() -> String {
    let hash = env!("LOOKINGLASS_GIT_HASH");
    let mut s = env!("CARGO_PKG_VERSION").to_string();
    if TESTING {
        s += " testing";
    }
    if !hash.is_empty() {
        s += &format!(" ({hash})");
    }
    s
}

fn env(k: &str) -> Option<PathBuf> {
    std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> Option<PathBuf> {
    if cfg!(windows) { env("USERPROFILE") } else { env("HOME") }
}

fn config_base() -> Option<PathBuf> {
    if cfg!(windows) { env("APPDATA") } else { env("XDG_CONFIG_HOME").or_else(|| home().map(|h| h.join(".config"))) }
}

fn local_base(xdg: &str, fallback: &str) -> Option<PathBuf> {
    if cfg!(windows) { env("LOCALAPPDATA") } else { env(xdg).or_else(|| home().map(|h| h.join(fallback))) }
}

fn folder(stable: bool) -> &'static str {
    match (cfg!(windows), stable) {
        (true, true) => STABLE_NAME,
        (true, false) => APP_NAME,
        (false, true) => STABLE_ID,
        (false, false) => APP_ID,
    }
}

/// Settings and the user's own control lists.
pub fn config_dir() -> Option<PathBuf> {
    Some(config_base()?.join(folder(!TESTING)))
}

/// Last-run summary.
pub fn state_dir() -> Option<PathBuf> {
    Some(local_base("XDG_STATE_HOME", ".local/state")?.join(folder(!TESTING)))
}

/// RetroArch slang shaders (shared by both channels).
pub fn shaders_dir() -> PathBuf {
    local_base("XDG_DATA_HOME", ".local/share")
        .unwrap_or_default()
        .join(folder(true))
        .join("slang-shaders")
}

/// Default recordings folder (shared by both channels).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn recordings_dir() -> PathBuf {
    home().unwrap_or_default().join("Videos").join("LookinGlass")
}

/// Testing build, first run: start from a copy of the normal app's
/// settings and control lists, so testing begins from the familiar setup.
/// Never writes to the normal app's folders.
pub fn seed_testing_settings() {
    if !TESTING {
        return;
    }
    let (Some(base), Some(dir)) = (config_base(), config_dir()) else { return };
    let stable = base.join(folder(true));
    if dir.exists() || !stable.join("settings.conf").exists() {
        return;
    }
    let copy = || -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        std::fs::copy(stable.join("settings.conf"), dir.join("settings.conf"))?;
        if let Ok(rd) = std::fs::read_dir(stable.join("controls")) {
            std::fs::create_dir_all(dir.join("controls"))?;
            for e in rd.flatten() {
                if e.path().is_file() {
                    std::fs::copy(e.path(), dir.join("controls").join(e.file_name()))?;
                }
            }
        }
        Ok(())
    };
    match copy() {
        Ok(()) => log::info!("testing build: copied settings from {} to {}", stable.display(), dir.display()),
        Err(e) => log::warn!("testing build: couldn't copy settings from {}: {e}", stable.display()),
    }
}
