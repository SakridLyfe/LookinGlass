# LookinGlass on Windows

Status (2026-12-05): installer work is under way (PACKAGING.md tasks 3-4):
`packaging\windowsuild.ps1` builds the normal app, a portable zip and
the installer (Inno Setup 6 is installed; Standard and Portable tested
unattended). `testing.cmd` gives the testing
build a Start-menu entry.

Status (2026-12-03):
- **Linux works.** See README.md for the numbers.
- **Windows builds and captures.** Tasks 1-3 below are done: the build is
  clean (`lookinglass-pad` is Linux-only and says so), `src/capture/mf.rs`
  streams the 4K60 Pro MK.2 through Media Foundation, and `clock.rs` is QPC.
- First numbers (1080p59.94 YUY2, RTX 5080, Vulkan, 4K fullscreen, no
  presentation feedback yet): driver timestamp -> present done 0.84 ms p50 /
  1.16 ms p99, 0 sequence gaps, forced renegotiation ~50 ms. MF sample times
  are QPC-based, so `driver ts -> dequeue` (~0.2 ms) is real.
- The driver offers YUY2, YV12, NV12, RGB24, RGB32 and P010 at the current
  input size; it starts in **YUY2**, so task 4 (NV12) isn't needed.
  RGB24 (`--pixel-format bgr3`) is bottom-up and gets flipped with a copy:
  ~1 ms slower than YUY2.
- Task 5 is done: Windows now defaults to the **DX12** backend
  (`WGPU_BACKEND=vulkan` still works, without feedback), and
  `src/feedback/dxgi.rs` turns `GetFrameStatistics` into per-frame
  `Presented` events. At a fixed refresh the vblank QPC time is the scanout
  time. Under G-Sync it is when the panel *started waiting* in vblank, often
  before the present; those frames (nearly all at 60 fps on the 240 Hz
  monitor) are stamped when the present returned: a lower bound, flagged
  vsync-only (0x1) instead of 0x3.
- G-Sync fullscreen, 1080p59.94, Mailbox: driver timestamp -> on screen
  0.94 ms p50 / 1.25 ms p99 (lower bound), on-screen interval sd 0.64 ms,
  2 of 833 intervals off by >2 ms; the pacer detects VRR and stays off.
  Fifo is the same within noise.
- Still to do for task 5: confirm the VRR numbers with PresentMon (needs an
  elevated terminal: `winget install Intel.PresentMon.Console`, then
  `presentmon --process_name lookinglass.exe --output_file pm.csv` while
  running; compare `MsUntilDisplayed`).
- Task 6 is done except one open question: the G-Sync fullscreen,
  windowed and fixed-240 Hz rows (three 90 s runs each with pacing off and
  on) are in README.md's Windows section. Fixed-refresh judder depends on
  the source/display phase (0 to 1279 blips unpaced). The pacer's false
  VRR latch on Windows is fixed (`FLAG_ON_GRID`), but it hasn't been
  measured in a bad-phase run since. Repeat
  `lookinglass --fullscreen --monitor \\.\DISPLAY1 --duration 90 --pace on`
  until a run logs "pacing: compositor deadline" and holds frames.
  Windowed runs need `launch_mode=windowed` in
  `%APPDATA%\LookinGlass\settings.conf` (there is no `--windowed`).
- Task 7 (2026-12-05): audio works in WASAPI shared mode at ≥ 61 ms.
  Exclusive mode for the card's input crashed Elgato's driver
  (`SC0710.X64.SYS`, BSOD), so it was removed; details under task 7.

This file is the hand-over for the Windows session: set up the machine, then
work through the task list.

## 1. Set up the machine

Run these in PowerShell or Windows Terminal:

```powershell
winget install Git.Git
winget install GitHub.cli
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

Then open a new terminal so PATH updates, and run:

```powershell
rustup default stable-msvc
gh auth login          # GitHub.com → HTTPS → login with a web browser
```

Capture card driver: install Elgato's Windows driver for the **4K60 Pro
MK.2**. It comes with the 4K Capture Utility; get it from
elgato.com → Downloads → 4K60 Pro MK.2. After a reboot it
should appear in Device Manager under "Sound, video and game controllers" or
"Cameras" as *Game Capture 4K60 Pro MK.2*.

To check the card, open the 4K Capture Utility (or OBS) once and confirm the
Switch picture shows. Then **close it**. On Windows, capture devices are
usually exclusive to one app at a time, unlike the sc0710 driver on Linux.

Display settings for smoothness:
- NVIDIA Control Panel → Set up G-SYNC → enable for **windowed and full
  screen mode** on the 4K 240 Hz monitor (the one that is DP-6 on Linux).
- Windows Settings → Display → Graphics → *Optimizations for windowed games*:
  On. Borderless fullscreen then gets independent flip and VRR.

## 2. Get the code and build

```powershell
cd $HOME\Projects        # or wherever you keep code
gh repo clone SakridLyfe/LookinGlass
cd LookinGlass
cargo build --release
.\target\release\lookinglass.exe --help
```

Running it without arguments currently ends with the "not implemented"
error. That is expected until task 2 below is done.

## 3. Task list for the Windows port

Do these in order. Each one should end with the app building, and run tests
where relevant.

1. **Build check.** Fix any Windows-only compile errors: unused imports,
   `cfg` gaps. Commit.

2. **Media Foundation capture**, in `src/capture/mf.rs` (the plan is also in
   its header):
   - Add target-gated deps in `Cargo.toml`:
     `[target.'cfg(windows)'.dependencies] windows = { version = "...", features = ["Win32_Media_MediaFoundation", "Win32_System_Com", "Win32_Foundation", "Win32_System_Performance"] }`.
   - `MFStartup`, then enumerate `MFEnumDeviceSources` with
     `MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP`. `--device` should match a
     friendly-name substring; default `"4K60 Pro"`. Print the list if nothing
     matches.
   - `MFCreateSourceReaderFromMediaSource` with `MF_LOW_LATENCY = TRUE` and
     `MF_READWRITE_DISABLE_CONVERTERS = TRUE`. Use the **current native media
     type** and don't force one (the Windows equivalent of "no S_FMT"). Log
     every native type the driver offers. That tells us whether 1440p60
     arrives as YUY2, NV12 or RGB24.
   - Capture thread: synchronous `ReadSample` in a loop. Wrap the
     `IMFMediaBuffer` in a `FrameData` impl that locks it with
     `IMF2DBuffer2::Lock2DSize` (for the real pitch) and unlocks it on drop.
     `t_capture` = sample time (100 ns QPC units → ns). `t_dequeue` =
     `clock::now_ns()`. Publish to the `Mailbox` exactly as `v4l2.rs` does.
   - Stream flags `MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED` and
     `CURRENTMEDIATYPECHANGED` are the `SOURCE_CHANGE` equivalent: re-read
     the type, bump `generation`, count a renegotiation. Also restart the
     reader after 3 s without samples, as the Linux watchdog does.
   - Honour `mailbox.stop` and `mailbox.force_renegotiate`.

3. **QPC clock** in `src/clock.rs`: `QueryPerformanceCounter` scaled by
   `QueryPerformanceFrequency` to ns. MF sample times and DXGI statistics use
   the same clock, so all stats stay comparable.

4. **NV12 path**, only if the driver delivers NV12:
   - Add `PixelFormat::Nv12` in `capture/mod.rs`.
   - In `render.rs`, upload the luma plane plus the half-height chroma plane
     as one `R8Uint` texture `stride` wide and `height * 3 / 2` tall.
   - Add `mode 2` to `convert.wgsl`.
   - RGB24 from MF is bottom-up BGR: flip the rows in the shader, or use a
     negative stride.

5. **Measure.** Until there is presentation feedback, use **PresentMon**
   (`winget install Intel.PresentMon`). Its `MsBetweenDisplayChange` column
   shows judder, and its display-latency column shows present → screen. Then
   add our own: `src/feedback/` on Windows via
   `IDXGISwapChain::GetFrameStatistics`. Get the swapchain from wgpu's DX12
   backend with `Surface::as_hal`. Fill in the same `Feedback::Presented`
   events, so `stats.rs` and `pacing.rs` work unchanged.

6. **Compare and document.** Run the same matrix as on Linux and add a
   Windows section to README.md:
   - G-Sync borderless fullscreen on the 4K 240 Hz monitor (the headline
     number)
   - fixed 240 Hz with `--pace on` and `--pace off`
   - windowed

   Commands:
   `lookinglass --fullscreen --duration 90 --csv win-fs.csv`, then the
   others.

7. **Audio check.** Done; findings in README.md's Windows section.
   - cpal/WASAPI works unchanged and finds the card's endpoint by name.
   - Latency is ≥ 61 ms, not ~10: the Elgato input and the G935 output are
     both fixed at a 10 ms shared-mode period (no `IAudioClient3` small
     periods), so the requested 128 frames are ignored. The Elgato driver
     also gives no capture timestamps; the input part is now reported as
     the packet length, a floor ("latency ≈ ≥ …" in the summary).
   - Going lower needs WASAPI exclusive mode (3 ms periods), which cpal
     lacks. Tried for the card input only (own WASAPI code, event-driven,
     minimum period, shared mode as fallback): the first run blue-screened
     with `PAGE_FAULT_IN_NONPAGED_AREA`, failing in `SC0710.X64.SYS`
     (Elgato driver 1.1.0.195, 2021-09). The same driver hung or crashed
     the PC four more times that night (2026-12-04/05), mostly with
     LookinGlass not running, and Windows wrote no dump. The code was
     dropped; audio stays in shared mode (≥ 61 ms).
   - Before trying again: install a newer Elgato driver, check the card is
     stable on its own for a while, and start with exclusive mode at the
     default 10 ms period rather than the 3 ms minimum.
8. **Recording (low priority, may never be done).** Decided 2026-12-05:
   GPU Screen Recorder on Linux and NVIDIA ShadowPlay on Windows are good
   enough, so this waits unless built-in recording is wanted. Notes kept
   for then:
   - On Linux, recording runs GPU Screen Recorder as a second reader of the
     card (`src/record.rs`). On Windows the card can only be opened by one
     app at a time, so LookinGlass has to encode itself. Use a Media
     Foundation `IMFSinkWriter` with the NVENC hardware encoder (HEVC, MP4),
     fed from the same frames the viewer shows, plus the card's audio
     endpoint via WASAPI.
   - The menu's Recording ▸ entries and Alt+F9 / Alt+F10 already exist; on
     Windows they show "not available yet".
   - Until then, NVIDIA App (ShadowPlay) instant replay with desktop capture
     records the LookinGlass window. That's the displayed image, not native
     card frames.

## Notes that carry over from Linux

- **Shared, platform-neutral code:** the frame-driven loop (present on
  dequeue, no render tick), the latest-frame-wins mailbox, the GPU colour
  conversion, 1:1/fit scaling, the stats and the phase pacer. Only capture,
  clock and feedback are per platform.
- **What to beat:** on Linux with VRR, driver timestamp → on screen is
  1.24 ms p50 / 1.35 ms p99, with zero judder. Without VRR, the compositor
  adds a refresh (~7 ms) and the pacer keeps judder down.
- **Monitor names:** `--monitor NAME` matches winit's monitor name. On
  Windows that is something like `\\.\DISPLAY1`. Run once with a wrong name
  to see the list in the log.
- **Bandwidth:** the card's PCIe x2 link (5 GT/s) is enough for 1440p60 but
  not 4K60 RGB. That's a hardware limit and the same on Windows.

## Starting a Claude Code session on Windows

Open the `LookinGlass` folder in Claude Code (desktop app → Code tab) and
say:

> Read WINDOWS.md and README.md, then work through the Windows task list,
> starting with the build check.

Claude Code also reads [CLAUDE.md](CLAUDE.md) by itself, which points to
the feature chart ([PARITY.md](PARITY.md)) and the installer plan
([PACKAGING.md](PACKAGING.md)). Claude's memory doesn't carry over between
machines. README.md, these files and the git history are the shared
context, so keep them updated as the port progresses.
