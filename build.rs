//! Build channel: `LOOKINGLASS_CHANNEL=stable` builds the normal app (what
//! installers and install.sh ship). Anything else, e.g. a plain
//! `cargo build`, is the testing build, which keeps its own settings and
//! window identity so it never disturbs the installed app.
fn main() {
    println!("cargo:rerun-if-env-changed=LOOKINGLASS_CHANNEL");
    println!("cargo:rustc-check-cfg=cfg(lg_stable)");
    if std::env::var("LOOKINGLASS_CHANNEL").as_deref() == Ok("stable") {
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
}
