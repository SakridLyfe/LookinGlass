//! Build channel: `LOOKINGLASS_CHANNEL=stable` builds the normal app (what
//! installers and install.sh ship). Anything else, e.g. a plain
//! `cargo build`, is the testing build, which keeps its own settings and
//! window identity so it never disturbs the installed app.
fn main() {
    println!("cargo:rerun-if-env-changed=LOOKINGLASS_CHANNEL");
    println!("cargo:rustc-check-cfg=cfg(lg_stable)");
    let stable = std::env::var("LOOKINGLASS_CHANNEL").as_deref() == Ok("stable");
    if stable {
        println!("cargo:rustc-cfg=lg_stable");
    }
    let hash = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=LOOKINGLASS_GIT_HASH={hash}");
    println!("cargo:rerun-if-changed=.git/HEAD");

    // Windows: icon (the testing build's has an orange T) and version info,
    // shown in Explorer, the taskbar and Task Manager.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let (icon, name) = if stable {
            ("packaging/windows/lookinglass.ico", "LookinGlass")
        } else {
            ("packaging/windows/lookinglass-testing.ico", "LookinGlass Testing")
        };
        println!("cargo:rerun-if-changed={icon}");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(icon)
            .set("ProductName", name)
            .set("FileDescription", name)
            .set("CompanyName", "LookinGlass")
            .set("LegalCopyright", "MIT OR Apache-2.0")
            .set("OriginalFilename", "lookinglass.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=no icon/version resource: {e}");
        }
    }
}
