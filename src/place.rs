//! Put our window on a given display.
//!
//! Wayland gives clients no say over window position, and KWin restores a
//! window to its original placement when it leaves fullscreen. On KDE we ask
//! KWin directly: load a one-shot KWin script over D-Bus that finds our
//! window (app id + pid) and centres it on the named output, shrinking it to
//! fit if needed. Elsewhere this is a no-op (Windows positions the window at
//! creation instead, see main.rs).

#[cfg(target_os = "linux")]
pub fn move_to_output(output: &str) {
    let output = output.to_string();
    std::thread::spawn(move || {
        if let Err(e) = kwin_move(&output) {
            log::warn!("couldn't place the window on {output}: {e}");
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn move_to_output(_output: &str) {}

#[cfg(target_os = "linux")]
fn kwin_move(output: &str) -> Result<(), String> {
    use std::process::Command;
    let pid = std::process::id();
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("lookinglass-place-{pid}.js"));
    let plugin = format!("lookinglass-place-{pid}");
    let name = output.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!(
        r#"(function () {{
    const out = workspace.screens.find(s => s.name === "{name}");
    if (!out) return;
    const g = out.geometry;
    for (const w of workspace.windowList()) {{
        if (w.pid !== {pid} || w.resourceClass !== "lookinglass" || w.fullScreen) continue;
        const f = w.frameGeometry;
        const scale = Math.min(1, (g.width - 40) / f.width, (g.height - 40) / f.height);
        const width = Math.round(f.width * scale), height = Math.round(f.height * scale);
        w.frameGeometry = {{
            x: Math.round(g.x + (g.width - width) / 2),
            y: Math.round(g.y + (g.height - height) / 2),
            width: width,
            height: height
        }};
    }}
}})();
"#
    );
    std::fs::write(&path, script).map_err(|e| e.to_string())?;
    let gdbus = |obj: &str, method: &str, args: &[&str]| -> Result<String, String> {
        let out = Command::new("gdbus")
            .args(["call", "--session", "--dest", "org.kde.KWin", "--object-path", obj, "--method", method])
            .args(args)
            .output()
            .map_err(|e| format!("gdbus: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    };
    let _ = gdbus("/Scripting", "org.kde.kwin.Scripting.unloadScript", &[&plugin]);
    let id = gdbus("/Scripting", "org.kde.kwin.Scripting.loadScript", &[path.to_str().unwrap_or_default(), &plugin])?;
    // "(5,)" -> 5
    let id: i64 = id.trim_matches(|c| c == '(' || c == ')' || c == ',').trim().parse().map_err(|_| format!("loadScript returned {id}"))?;
    if id < 0 {
        return Err("KWin refused the script".into());
    }
    let run = gdbus(&format!("/Scripting/Script{id}"), "org.kde.kwin.Script.run", &[]);
    let _ = gdbus("/Scripting", "org.kde.kwin.Scripting.unloadScript", &[&plugin]);
    let _ = std::fs::remove_file(&path);
    run.map(|_| log::info!("asked KWin to place the window on {output}"))
}
