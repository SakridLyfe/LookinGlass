# Installers: standard and portable, on Linux and Windows

Goal: LookinGlass installs like any other app on both platforms, with a
choice of two kinds of install:

- **Standard:** installed system-wide or for the current user. It has an
  app-menu / Start-menu entry and an uninstaller, and keeps settings in the
  platform's usual places.
- **Portable:** one folder (Windows) or one file (Linux AppImage) that runs
  from anywhere, such as a USB stick. It keeps its settings beside itself
  and leaves nothing behind on the machine.

Status (2026-12-05): directories are now decided in one place
(`src/paths.rs`), and builds come in two channels: a plain `cargo build`
is the **testing build** ("LookinGlass Testing", own settings), and
`LOOKINGLASS_CHANNEL=stable` is the **normal app**. Every installer and
release build must set `LOOKINGLASS_CHANNEL=stable`.

Done since: the portable rule (`LookinGlass-data`), `--version`, a log
file, the Windows app changes (icons, version info, no console, static
CRT), the portable zip and the Inno Setup installer. Tested unattended on
Windows: Standard install, run, uninstall (settings kept), and Portable
(`/PORTABLE=1 /DIR=…`), which wrote nothing outside its folder. Testing launchers:
`testing.cmd` on Windows, `./install.sh --testing` on Linux. Track progress in
[PARITY.md](PARITY.md) under *Install and distribution*.

## Today

- Linux: `./install.sh` builds from source and installs for the current
  user. It puts the binary in `~/.local/bin`, adds a `.desktop` entry and
  icon, and has `--uninstall`. `--service` installs the controller bridge
  as a system service (with sudo), and `--with-shaders` git-clones the
  RetroArch shaders.
- Windows: nothing. You run `target\release\lookinglass.exe` from a build.

Where things are kept today (`src/paths.rs`; the testing build uses
`lookinglass-testing` / `LookinGlass Testing` for the first two rows):

| What | Linux | Windows |
|---|---|---|
| settings, custom control lists | `$XDG_CONFIG_HOME/lookinglass` (`~/.config/lookinglass`) | `%APPDATA%\LookinGlass` |
| last-run summary | `$XDG_STATE_HOME/lookinglass` (`~/.local/state/lookinglass`) | `%LOCALAPPDATA%\LookinGlass` |
| shaders (shared) | `$XDG_DATA_HOME/lookinglass/slang-shaders` | `%LOCALAPPDATA%\LookinGlass\slang-shaders` |
| recordings (shared) | `~/Videos/LookinGlass` (`--record-dir`) | (no recording yet) |

## Design

### Portable mode (shared code, do first)

1. Done: `src/paths.rs` is the one place that decides directories
   (`config_dir()`, `state_dir()`, `shaders_dir()`, `recordings_dir()`),
   with the stable/testing channel and `--version`.
2. Portable rule, the same on both platforms: if a directory named
   **`LookinGlass-data`** sits next to the executable, every directory
   above lives inside it, and nothing is written anywhere else.
   - For an AppImage, "next to the executable" means next to the
     `.AppImage` file. The `APPIMAGE` environment variable gives its real
     path; `current_exe()` would point inside the read-only mount.
   - Portable packages ship with that folder already created. Standard
     installs never have it. A user can switch a plain build to portable
     by creating the folder.
3. Show the mode in the log summary and in Settings (e.g. "Portable: data
   in …"), so it's never a mystery where settings went.
4. What portable can't do (both need root on Linux): the controller
   bridge service and the HDR udev rule. Their menu entries already
   explain what's missing; mention "needs the standard install" there.

### Shaders without git

`install.sh --with-shaders` uses git, which a Windows or portable user
won't have. Add a **Download shaders…** menu entry instead. It fetches
the libretro `slang-shaders` archive from GitHub as a zip into
`data_dir()`, with progress in the menu, and offers an update later. The
shaders are GPL and stay a separate download, as now.

### Version

Show the version (`CARGO_PKG_VERSION`, plus the git hash when built from a
checkout) in `--version`, the log summary and the Settings menu. Releases
are git tags `vX.Y.Z` matching `Cargo.toml`.

## Linux (do on the Arch machine)

**Standard: an Arch package.**
- Put a `PKGBUILD` in `packaging/arch/` that builds from a release tag
  (later also `-git` for main). Users install it with `makepkg -si`; it
  can go to the AUR later.
- It installs:
  - `/usr/bin/lookinglass` and `/usr/bin/lookinglass-pad`
  - `/usr/share/applications/lookinglass.desktop` (generated from
    `packaging/lookinglass.desktop.in` with `@BIN@` = `lookinglass`)
  - `/usr/share/icons/hicolor/scalable/apps/lookinglass.svg`
  - the HDR rule as `/usr/lib/udev/rules.d/99-lookinglass-hdr.rules`
  - the bridge unit as `/usr/lib/systemd/system/lookinglass-pad.service`,
    installed but not enabled
- `packaging/lookinglass-pad.service.in` needs two changes for a package:
  - `ExecStart=/usr/bin/lookinglass-pad`
  - `Documentation=` should point to the GitHub INPUT.md, not `@REPO@`
- The service template also fills in the user's own group (`@GROUP@`),
  which a package can't know. Use a fixed group instead, e.g. create
  `lookinglass` with sysusers.d and tell users to join it, or use `wheel`
  as the HDR rule does.
- Dependencies: `pipewire`, `vulkan-icd-loader`, `wayland`, `bluez`.
  Optional: `gpu-screen-recorder` (recording), `kscreen` (main display).
  Build dependencies: `rust`/`cargo`, `clang` if needed.
- Keep `install.sh` as the developer's per-user install from a checkout,
  and say so in the README.

**Portable: an AppImage**, plus a plain `.tar.gz` (binary, `.desktop`, icon
and an empty `LookinGlass-data/`).
- Build it with `linuxdeploy` (or `cargo-appimage`). Don't bundle
  libpipewire, libvulkan, libwayland or GPU drivers: they must come from
  the host.
- The AppImage gets its desktop integration from the user's AppImage
  tooling (Gear Lever, AppImageLauncher); the app doesn't install itself.

## Windows (do on the Windows machine)

**App changes first:**
- Embed the icon and version info in the `.exe` with a `build.rs` using
  `winresource`. The `.ico` comes from `packaging/lookinglass.svg`; render
  16–256 px sizes once and commit the `.ico` in `packaging/windows/`.
- In release builds use
  `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`,
  so no console window opens. Logs must then go to a file in
  `state_dir()`, e.g. `lookinglass.log`, keeping the last few runs.
- Link the C runtime statically
  (`.cargo/config.toml`: `[target.x86_64-pc-windows-msvc] rustflags = ["-C", "target-feature=+crt-static"]`),
  so the installer doesn't need the VC++ redistributable.

**Standard: an Inno Setup installer** (`packaging/windows/lookinglass.iss`,
built with `ISCC.exe`, `winget install JRSoftware.InnoSetup`).
- Per-user by default, so no admin prompt: installs to
  `%LOCALAPPDATA%\Programs\LookinGlass`. There's an option for
  all users in `Program Files`.
- Start-menu shortcut; optional desktop shortcut.
- Uninstaller listed in Settings ▸ Apps. On uninstall it asks whether to
  remove settings too (`%APPDATA%\LookinGlass`, `%LOCALAPPDATA%\LookinGlass`).
- The first wizard page offers **Standard** or **Portable**:
  - Portable just extracts to a chosen folder (e.g. a USB stick) and
    creates `LookinGlass-data\` there. It writes no shortcuts, uninstaller
    or registry entries.
- The installer can't ship Elgato's driver. On the last page, check
  whether the card's driver is present and, if not, link to Elgato's
  downloads page. (Note in the README: driver 1.1.0.195 crashed this
  machine repeatedly; see WINDOWS.md task 7.)
- WiX/MSI is the alternative if MSI is ever needed (company deployment);
  winget accepts either.

**Portable: also a plain `.zip`** (`lookinglass.exe`, an empty
`LookinGlass-data\`, the license files).

**Signing:** releases are unsigned at first, so SmartScreen shows "Windows
protected your PC → More info → Run anyway". Mention it in the README.
Signing (e.g. Azure Trusted Signing) can come later.

## Release builds (GitHub Actions)

- `.github/workflows/ci.yml`: on every push and pull request, run
  `cargo build --release` and the tests on `ubuntu-latest` (or an Arch
  container) and on `windows-latest`. This also fixes the gap that
  Windows-side merges can't compile-check Linux (a dependency needs a
  Linux C++ compiler).
  - The Linux job needs these dev packages:
    - PipeWire (`libpipewire-0.3-dev`)
    - Wayland (`libwayland-dev`)
    - `libxkbcommon-dev`
    - `libclang-dev` for bindgen
    - a C++ compiler
- `.github/workflows/release.yml`: on a `v*` tag, build the four artifacts
  (AppImage, Linux tarball, Windows setup `.exe`, Windows zip) and attach
  them to a GitHub Release. The Arch package builds from the tag's source
  tarball, so it needs no artifact.

## Order of work

| # | Task | Where |
|---|---|---|
| 1 | ~~`src/paths.rs`, portable rule, `--version`~~ (done; portable tested on Windows); version in the Settings menu still to do | either (shared code) |
| 2 | CI workflow (build both platforms) | either |
| 3 | ~~Windows app changes (icon, version resource, no console + log file, static CRT)~~ done | Windows |
| 4 | ~~Windows installer (Inno Setup, standard/portable) + zip~~ done; still to do: click through the wizard once by hand | Windows |
| 5 | Arch PKGBUILD, service/udev changes | Linux |
| 6 | AppImage + tarball | Linux |
| 7 | Download shaders… menu entry | either |
| 8 | Release workflow, first tagged release | either, after 3–6 |

After each task, update PARITY.md and this file's status line.
