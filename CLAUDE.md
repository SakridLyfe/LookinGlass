# LookinGlass: notes for Claude Code

LookinGlass is a low-latency viewer for a console (Switch 2) on an Elgato
4K60 Pro MK.2 capture card. It's developed on two machines: **Arch Linux
(KDE/KWin, Wayland)** and **Windows 11**. Claude's memory doesn't carry
over between them, so this repo is the shared context: keep these files
current.

**Goal: the same features on both platforms**, each installed like a normal
app (standard or portable).

## Read first

| File | What it holds |
|---|---|
| [PARITY.md](PARITY.md) | feature chart, Linux vs Windows. **Update it whenever a feature changes on either platform.** |
| [PACKAGING.md](PACKAGING.md) | installer plan (standard + portable, both platforms), split into tasks by machine |
| [WINDOWS.md](WINDOWS.md) | Windows port: status, findings, remaining tasks (recording = task 8) |
| [README.md](README.md) | user docs and all measurements (Linux and a Windows section) |
| [INPUT.md](INPUT.md) | controller bridge (`lookinglass-pad`; Linux now, Windows plan in its *Windows* section) |

## Testing build vs. the normal app

A plain `cargo build` makes **LookinGlass Testing**. It has its own
settings and last-run folders, its own window class
`lookinglass-testing`, and "Testing" in the title. The installed app is
built with `LOOKINGLASS_CHANNEL=stable` (`install.sh` and
`packaging\windowsuild.ps1` do this in `target/stable`), so testing
never disturbs it. One-click launchers for the testing build:
`./install.sh --testing` (Linux menu entry) and `testing.cmd` (Windows
Start-menu entry). Logs: `lookinglass.log` in the state folder (last 3
runs). On Windows, release builds have no console; piped output
(`2>&1 | Select-String …`) still works. All directories come from
`src/paths.rs`; don't build paths anywhere else. Use the testing build
for every run and measurement, and leave the user's installed app alone.

## Working rules

- Platform code is behind `cfg`. Linux: V4L2 capture, Wayland feedback,
  PipeWire audio, KWin helpers, recording, HDR driver switch, controller
  bridge. Windows: Media Foundation, QPC clock, DXGI feedback. Everything
  else is shared, so a change there affects both platforms.
- One platform can't compile-check the other here: building for Linux on
  Windows fails on a C++ dependency. After pulling work done on the other
  machine, build and run a short test before building on top of it (until
  CI exists, PACKAGING.md task 2).
- Measure, don't guess. Latency claims come with a run:
  - `lookinglass --duration 10` writes a summary to the log and to
    `last-run.txt`.
  - `--csv` writes per-frame stats.
  - Keep README's tables honest, e.g. mark lower bounds as such.
- Commit per task with a message that records the finding, not just the
  change. Work on a branch and merge through a pull request into `main`.
- Never push or merge without the user's OK.

## Linux session: start here (2026-12-05)

The Windows port was merged into `main` from the Windows machine and has
**not been built on Linux yet**. The shared-code changes were reviewed and
should leave Linux unchanged. Things to check:

- the controller bridge (`cfg` gating in `src/bin/lookinglass-pad`)
- the `aes` dependency, now Linux-only
- feedback `attach()`
- the pacer's `FLAG_ON_GRID`, never set on Wayland

1. `git pull`, `cargo build --release`, `cargo test`, then a 30 s run.
   This is now the testing build. Check that its window shows "LookinGlass
   Testing", that it copied `~/.config/lookinglass` to
   `~/.config/lookinglass-testing` on first run, and that "Center window"
   still works (the KWin script matches the `lookinglass-testing` class).
   Then run `./install.sh` once, and confirm the installed app still says
   `LookinGlass 0.1.0` with `--version` and uses `~/.config/lookinglass`.
   Run `./install.sh --testing`: "LookinGlass Testing" should be in the
   menu with the orange-T icon, and its window should be paired with it.
   Check that `~/.local/state/lookinglass-testing/lookinglass.log` is
   written. Logs now go through a pipe to the file and stderr, so
   terminal colours may be gone; that's fine.
   Portable mode: run from a folder that has a `LookinGlass-data`
   directory next to the binary, and check that everything lands there.
   Compare the summary with README's Linux numbers (VRR: driver ts → on
   screen ≈ 1.24 ms p50, zero judder).
2. Then the Linux installer tasks in PACKAGING.md (Arch PKGBUILD, AppImage).
   Task 1 there (`src/paths.rs`, portable rule) is shared code: whichever
   machine starts first does it.
3. Update PARITY.md's Linux column for anything you verify.
