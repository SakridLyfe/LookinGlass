# Feature parity: Linux and Windows

The goal is one app with the same features on both platforms. This chart
tracks where each feature stands. **Update it in the same commit as any
change that adds, removes or fixes a feature on either platform**, and
bump the date.

Last updated: 2026-12-05 (recording on Windows left to ShadowPlay; controller bridge on Windows: possible, plan in INPUT.md).

Legend:
- ✅ works and was tested on this platform
- 🟡 should work (shared code) or works partly, but isn't tested here
- ❌ missing or broken
- ➖ doesn't apply on this platform

## Capture and display

| Feature | Linux | Windows | Notes |
|---|---|---|---|
| Capture from the 4K60 Pro MK.2 | ✅ V4L2, sc0710 driver | ✅ Media Foundation, Elgato driver | Windows: one app at a time can open the card |
| Native formats, no conversion on the CPU | ✅ YUYV, BGR3 | ✅ YUY2, RGB24 (flipped) | |
| Recovery (watchdog, renegotiation, Restart capture) | ✅ | ✅ | |
| Presentation feedback (on-screen time) | ✅ wp_presentation | ✅ DXGI frame statistics | Windows VRR: lower bound |
| VRR | ✅ KWin | ✅ G-Sync | |
| Phase pacer (fixed refresh) | ✅ | 🟡 | Windows: false VRR latch fixed; bad-phase run not measured |
| Fullscreen, windowed, content sizes | ✅ | ✅ | |
| Center window | ✅ KWin script | 🟡 winit | |
| Find the main display (On launch ▸ main display) | ✅ kscreen-doctor | ❌ | Windows falls back to the window's monitor |
| Scaling: Smooth, FSR 1, Pixel | ✅ | 🟡 | shared GPU code |
| Shader presets (RetroArch slang) | ✅ | ❌ | Windows looks in `%LOCALAPPDATA%\LookinGlass\slang-shaders` now, but nothing downloads them there (Linux: `install.sh --with-shaders`); PACKAGING.md task 7 |
| HDR output (HDR10 swapchain) | ✅ | 🟡 | Windows: source HDR is detected, output not tried |
| Switch the card between HDR passthrough and tonemap | ✅ sc0710 module params + udev rule | ❌ | Windows: set in Elgato's 4K Capture Utility |
| Source profiles | ✅ | 🟡 | |

## Audio

| Feature | Linux | Windows | Notes |
|---|---|---|---|
| Play the card's audio | ✅ ~50 ms | ✅ ≥ 61 ms | Windows: fixed 10 ms shared-mode periods |
| Audio buffer menu | ✅ | 🟡 | no effect on Windows (driver periods are fixed) |
| Output / input device menus | ✅ | 🟡 | |
| A/V mode (low latency / force sync) | ✅ | 🟡 | |
| Exclusive / low-latency audio | ➖ | ❌ | crashed Elgato's driver (WINDOWS.md task 7) |
| Warning about double audio from `switch2-audio` | ✅ | ➖ | |

## Controls (controller bridge)

| Feature | Linux | Windows | Notes |
|---|---|---|---|
| Send to console, key map, keyboard and mouse, gyro | ✅ `lookinglass-pad` service | ❌ | Windows' Bluetooth stack can't do it, but a USB adapter on the WinUSB driver with our own HCI code can (no custom driver). Needs a second adapter on this PC. Plan: INPUT.md, *Windows* |
| Controller overlay | ✅ | ❌ | reads the bridge's stats |
| Game control lists | ✅ | ➖ | built in, but only used by the bridge |

## Recording

| Feature | Linux | Windows | Notes |
|---|---|---|---|
| Record, instant replay, save replay | ✅ GPU Screen Recorder | ➖ use NVIDIA ShadowPlay | low priority: Windows keeps using ShadowPlay (records the LookinGlass window) unless built-in recording is wanted later (WINDOWS.md task 8) |
| Open recordings folder | ✅ | ➖ | |

## Overlays and stats

| Feature | Linux | Windows | Notes |
|---|---|---|---|
| Menu bar and menus | ✅ | ✅ | |
| Performance overlay | ✅ | 🟡 | |
| Summary log and `last-run.txt` | ✅ | ✅ | |
| `--csv` per-frame stats | ✅ | ✅ | |

## Install and distribution

See [PACKAGING.md](PACKAGING.md) for the plan.

| Feature | Linux | Windows | Notes |
|---|---|---|---|
| Testing build kept apart from the installed app (own name, settings, window class) | 🟡 not run yet | ✅ | `src/paths.rs`; plain `cargo build` = testing, `LOOKINGLASS_CHANNEL=stable` = normal |
| `--version` | 🟡 | ✅ | |
| One-click launcher for the testing build | 🟡 `./install.sh --testing` (menu entry; not run yet) | ✅ `testing.cmd` (Start-menu entry) | both start `target/release` from the checkout |
| Own icon for the testing build (orange T) | 🟡 | ✅ | `packaging/lookinglass-testing.svg`, `packaging/windows/*.ico` |
| Log file (`lookinglass.log`, last 3 runs, in the state folder) | 🟡 | ✅ | `src/logfile.rs` |
| No console window; program icon and version info | ➖ | ✅ | release builds; started from a terminal, it still prints there |
| Standard install (app menu, uninstall) | 🟡 `install.sh` (per user, builds from source) | ✅ installer (`packaging/windows/build.ps1`) | Windows: install, run, uninstall tested unattended; wizard pages not clicked through yet. Linux plan: Arch package |
| Portable mode (`LookinGlass-data` next to the program) | 🟡 code shared, not run | ✅ | `src/paths.rs` |
| Portable package | ❌ AppImage planned | ✅ zip and the installer's Portable option | |
| Prebuilt release downloads | ❌ | ❌ | plan: GitHub Actions on tags |
| CI build check | ❌ | ❌ | both platforms, on every push |
