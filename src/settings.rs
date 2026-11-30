//! Small persistent settings (key=value), e.g. volume and mute.
//! Linux: $XDG_CONFIG_HOME/lookinglass/settings.conf
//! Windows: %APPDATA%\LookinGlass\settings.conf

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Where control lists of the user's own go (controls.rs).
pub fn controls_dir() -> Option<PathBuf> {
    Some(path()?.parent()?.join("controls"))
}

fn path() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        env("APPDATA")?.join("LookinGlass")
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")))?.join("lookinglass")
    };
    Some(dir.join("settings.conf"))
}

#[derive(Default)]
pub struct Settings {
    map: BTreeMap<String, String>,
}

impl Settings {
    pub fn load() -> Self {
        let mut map = BTreeMap::new();
        if let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    if !k.trim().starts_with('#') {
                        map.insert(k.trim().to_string(), v.trim().to_string());
                    }
                }
            }
        }
        Settings { map }
    }

    pub fn get<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.map.get(key)?.parse().ok()
    }

    pub fn set(&mut self, key: &str, value: impl ToString) {
        self.map.insert(key.to_string(), value.to_string());
    }

    pub fn remove(&mut self, key: &str) {
        self.map.remove(key);
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut text = String::from("# LookinGlass settings (written by the app)\n");
        for (k, v) in &self.map {
            text += &format!("{k}={v}\n");
        }
        if let Err(e) = std::fs::write(&p, text) {
            log::warn!("can't save {}: {e}", p.display());
        }
    }
}
