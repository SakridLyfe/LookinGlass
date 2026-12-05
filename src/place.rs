//! Centre our window on a display, content-first.
//!
//! "Centred" means the video area (the client area, without the title bar)
//! sits in the middle of the display, so the picture is centred rather than
//! the window frame. If the window is bigger than the display it is shrunk
//! to fit (aspect kept), and it never goes above the top edge.
//!
//! Wayland gives clients no say over window position, and KWin restores a
//! window to its original placement when it leaves fullscreen. On KDE we ask
//! KWin directly: a one-shot KWin script, loaded over D-Bus, finds our
//! window (app id + pid) and moves it. Elsewhere main.rs positions the
//! window with winit instead.

/// Centre on the named output, or on the one the window is on (None).
#[cfg(target_os = "linux")]
pub fn center(output: Option<&str>) {
    let output = output.map(str::to_string);
    std::thread::spawn(move || {
        if let Err(e) = kwin_center(output.as_deref()) {
            log::warn!("couldn't centre the window: {e}");
        }
    });
}

#[cfg(not(target_os = "linux"))]
pub fn center(_output: Option<&str>) {}

#[cfg(target_os = "linux")]
fn kwin_center(output: Option<&str>) -> Result<(), String> {
    use std::process::Command;
    let pid = std::process::id();
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("lookinglass-place-{pid}.js"));
    let plugin = format!("lookinglass-place-{pid}");
    let find_out = match output {
        Some(name) => format!(
            "workspace.screens.find(s => s.name === \"{}\")",
            name.replace('\\', "\\\\").replace('"', "\\\"")
        ),
        None => "w.output".to_string(),
    };
    let app_id = crate::paths::APP_ID;
    let script = format!(
        r#"(function () {{
    for (const w of workspace.windowList()) {{
        if (w.pid !== {pid} || w.resourceClass !== "{app_id}" || w.fullScreen) continue;
        const out = {find_out};
        if (!out) return;
        const g = out.geometry;
        const f = w.frameGeometry, c = w.clientGeometry;
        // Decoration sizes around the video (client) area.
        const left = c.x - f.x, top = c.y - f.y;
        const right = (f.x + f.width) - (c.x + c.width), bottom = (f.y + f.height) - (c.y + c.height);
        // Shrink to fit the display if needed, keeping the video's aspect.
        const scale = Math.min(1, (g.width - left - right) / c.width, (g.height - top - bottom) / c.height);
        const cw = Math.round(c.width * scale), ch = Math.round(c.height * scale);
        // Centre the video area; keep the title bar on screen.
        let cx = Math.round(g.x + (g.width - cw) / 2);
        let cy = Math.round(g.y + (g.height - ch) / 2);
        cy = Math.max(cy, g.y + top);
        w.frameGeometry = {{ x: cx - left, y: cy - top, width: cw + left + right, height: ch + top + bottom }};
        print("lookinglass: centred on " + out.name + " at " + cx + "," + cy + " " + cw + "x" + ch);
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
    let id: i64 = id
        .trim_matches(|c| c == '(' || c == ')' || c == ',')
        .trim()
        .parse()
        .map_err(|_| format!("loadScript returned {id}"))?;
    if id < 0 {
        return Err("KWin refused the script".into());
    }
    let run = gdbus(&format!("/Scripting/Script{id}"), "org.kde.kwin.Script.run", &[]);
    let _ = gdbus("/Scripting", "org.kde.kwin.Scripting.unloadScript", &[&plugin]);
    let _ = std::fs::remove_file(&path);
    run.map(|_| log::info!("asked KWin to centre the window{}", output.map(|o| format!(" on {o}")).unwrap_or_default()))
}
