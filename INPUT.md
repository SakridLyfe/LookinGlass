# Input: controllers to the console (plan)

Goal: LookinGlass sends a PC controller (DualSense first; later other pads,
keyboard and mouse) to the Switch 2 as a Pro Controller 2 over the PC's own
Bluetooth adapter, configured from an **Input** menu. The working prototype is
`tools/switch2_pair_test.py` (pairing, reconnect, wake, ~15 ms press-to-air,
gyro).

## Architecture

```
LookinGlass (user)  ──unix socket──>  lookinglass-pad (system service)
  Input menu, Controllers panel          BLE controller emulation (hci0)
  overlay stats                          evdev input (DualSense, ...)
```

- **`lookinglass-pad`**: a second binary in this repo (Rust), a port of the
  Python prototype. It needs privileges the desktop app shouldn't have: the
  kernel Bluetooth management socket (Load Long Term Keys, advertising), a
  raw HCI socket (single-packet reports, link monitoring), and exclusive
  access to input devices. Installed once by `install.sh` with `sudo` as a
  systemd **system** unit; it runs idle until LookinGlass asks it to start.
  - Prefer `User=lookinglass-pad` + `AmbientCapabilities=CAP_NET_ADMIN
    CAP_NET_RAW` + `SupplementaryGroups=input` over plain root, if the key
    handling allows it (the prototype restarts bluetooth.service on exit
    because Load Long Term Keys replaces the kernel's LE key list; the port
    should instead re-load the existing keys alongside ours).
- **Socket**: `/run/lookinglass/pad.sock`, owned by a group the user is in.
  Line-delimited JSON: commands (start/stop, pair, connect, forget, set
  source, set mapping/gyro options) and pushed events (status, console
  player number, stats). Replaces the `$XDG_RUNTIME_DIR` stats file.
- LookinGlass works exactly as now when the service isn't installed; the
  Input menu then shows how to install it.

## Controls menu

Everyday items only: Send to console, Game, Key map (K), Control settings…
(the key map's Settings tab: mouse, stick, gyro, buttons per game), Measure
stick response, Use keyboard and mouse, Controllers…, Console.

## Controllers panel (order)

Modelled on Steam's controller order and DSX:

- **Player slots 1–4**, each a row: controller icon and name, connection
  (USB / Bluetooth), battery, the Switch's player number once the console
  assigns it (it sends it to the controller as the player lights, command
  0x09/0x07), and whether it's currently sending.
- **Reorder** with up/down arrows (and drag): slot order decides which PC
  controller drives which emulated Pro Controller and the order they connect,
  which is how the Switch hands out player numbers.
- **Identify**: rumble and flash the DualSense, and set its player LEDs and
  light bar to the slot's number/colour.
- **Available** section: other controllers seen on the PC, to drag into a
  slot. Remembered by Bluetooth address with a custom name and last-seen time
  (as DSX keeps `controllers.json`).
- Per-controller: name, motion on/off, deadzone, stick curve.

## Phases

1. **Service** (done 2026-11-30: same link, ~94 reports/s, ~9.5 ms in the
   adapter as the prototype; install with `./install.sh --service`, test with
   `lookinglass-pad ctl enable|disable|pair|forget|wake|status`).
   Port the prototype to Rust (`src/bin/lookinglass-pad.rs`),
   socket API, systemd unit and install step. Same behaviour as the script:
   single-packet reports, ≤1 in flight, wake on press, 30-byte motion
   carrier, bond file. LookinGlass overlay reads stats from the socket.
2. **Menu + single controller** (done 2026-11-30, except rumble from the console:
   its vibration format is only partly decoded). Input menu, Controllers panel with one slot,
   Identify, player number from the console, per-profile motion/button
   settings, rumble from the console to the DualSense (command 0x0A
   vibration data).
3. **Keyboard and mouse** (working 2026-11-30: capture that follows
   LookinGlass focus, Super/Alt+Tab pass-through, game profiles, Key map
   window, gyro/stick/hybrid mouse). Keys are rebound per game in the Key map
   window (src/keymap.rs holds actions and defaults). The stick model can
   be measured from the video (src/calibrate.rs); vertical and diagonal steps
   are tested on synthetic pictures only.
4. **Several controllers.** Each emulated Pro Controller needs its own
   Bluetooth identity. Test whether the RTL8761B can run several peripheral
   links with separate (random static) addresses from one adapter; otherwise
   one USB adapter per extra player.

## Phase 3 design (agreed 2026-11-30)

**Game profiles.** Controller settings belong to the game, not the capture
source, so they live in *game profiles* (Controls ▸ Game), separate from
LookinGlass's source profiles: mouse mode and sensitivities, gyro on/invert/
sensitivity, button layout, and later key bindings. The Switch never tells a
controller which game is running, so switching is manual; recognising a game
from the picture (e.g. its title screen) is a possible later addition.

**Mouse modes** (per game):

- *Right stick*: camera/aim through the stick, distance-preserving: mouse
  counts become turning owed; each report sends the deflection that delivers
  it through a model of the game's deadzone and response (XIM's approach).
- *Gyro*: mouse turns the controller's orientation, 1:1, for games that aim
  with motion.
- *Stick, gyro while aiming* (default): stick normally; gyro while the aim
  button (default ZL, e.g. Zelda's bow) is held, which is how most Switch
  games use motion aim.
- A toggle key flips stick and gyro on the fly.

**Capture.** While keyboard and mouse are being sent, the service grabs them
(EVIOCGRAB) so the desktop doesn't also react. **Right Ctrl** releases them
and takes them back; Ctrl+Alt+Esc always releases.

## Keyboard and mouse (phase 3): what works

Notes gathered from ConsoleTuner (Titan / MaxAim DI), antimicroX, reWASD and
Steam Input users, JoyShockMapper / GyroWiki, and our own gyro work.

**Mouse aim: prefer the gyro channel.** Mouse-to-stick is the hard part every
adapter fights: the game applies its own stick deadzone, response curve and
acceleration, so a mouse movement doesn't map to a fixed turn, and the stick
must snap back to centre between mouse reports (jitter). Our Pro Controller 2
has a motion channel the console reads as an orientation, and gyro aiming in
Switch games is linear and has no deadzone. So in games with gyro aim
(Zelda, Splatoon, Metroid Prime, most shooters):

- mouse counts → rotation: Δyaw = Δx·k, Δpitch = Δy·k (deg per count), folded
  into the orientation quaternion exactly like the DualSense gyro is. 1:1,
  no deadzone, no acceleration, no snap-back.
- one sensitivity value ("degrees per 1000 counts"), plus optional invert Y.
- a recenter key (the game's own recenter is usually a button; we can also
  reset our orientation).

**Mouse to right stick** (games without gyro aim, camera control):

- velocity, not position: counts per report interval × sensitivity →
  deflection.
- **deadzone compensation**: start output just outside the game's stick
  deadzone (console games often use different X/Y deadzones; ConsoleTuner
  tunes deadzone first, "until there are no gaps in slow movement").
- **acceleration cancel**: an exponent on the response (values below 1 boost
  slow movement) to undo the game's own acceleration curve; tuned after the
  deadzone. ConsoleTuner order: deadzone → shape → acceleration → sensitivity.
- **hold / decay**: keep the last deflection for a short time (one or two
  report intervals) after the mouse stops, then return to centre, so slow
  movement doesn't stutter between mouse reports. Smoothing over a short
  window trades latency for steadiness; useful at low DPI.
- **circular clamp** ("stickize") so diagonals don't exceed the stick's
  circle; antimicroX uses a wide diagonal range (65–90°) for mouse-to-stick.
- per-game profile (the response depends on the game), with a circle test:
  move the mouse in a circle and tune until the camera traces a circle.

**Keyboard to left stick (WASD):**

- each key adds a unit vector; normalise the sum so diagonals have length 1
  (not √2) and opposite keys cancel instead of leaving residue.
- **walk modifier** (e.g. hold Alt or Ctrl): scale to ~0.4–0.5 deflection;
  full deflection otherwise.
- a short ramp (antimicroX: even 0.01 s helps) avoids instant 0→1 jumps that
  some games treat as a dash.

**Buttons:** default layout like PC ports (Space = B/jump, E = A/interact,
Shift = sprint (L3 or a button per game), mouse buttons = ZR/ZL, wheel =
L/R or d-pad, Esc = Plus, Tab = Minus, Q/R = L/R), all remappable per
profile.

**Capturing the devices:** while "Send to console" is on with keyboard and
mouse as the source, the service grabs them exclusively (EVIOCGRAB) so the
desktop doesn't also act on the input, and releases them on a hotkey
(e.g. Ctrl+Alt+Esc, also shown in LookinGlass) or when sending stops.
LookinGlass's own shortcuts that don't overlap can stay; overlapping ones are
off while grabbed.

## Measuring the stick response

Controls > Measure stick response. The service holds the right
stick (`stick` command, at most 2 s at a time, only while LookinGlass is
focused); LookinGlass tracks the picture on the captured frames (block
matching, block shifts converted to turning angle, median). Tilts up to 40% are
held, right then left; faster ones are short swings around the starting view
(nearby scenery elsewhere moves differently, as the camera circles the
character). A few bisections find the edge of the dead zone. Speeds relative to
full tilt become a `Response` table (src/response.rs, saved per game), which
replaces the dead zone and curve settings. A warm-up spin first finds the HUD
(blocks that stay put while the rest moves) and leaves it out. Vertical and
diagonal swings at the end give the vertical speed and curve (Zelda: round
stick, vertical roughly 0.77 * g^2.1 of horizontal g) and whether the game
treats the stick's axes separately. Each starts at one end of the camera's
vertical range (full tilt first; the other end if that one can't be
followed) and is measured only until the camera stops, since some games
(Pokémon Sword) allow only a narrow band. Games at 30 frames/s show each
frame twice, so the tracker's speed (used to carry on over unmatched frames)
is taken over ~0.1 s. A tilt measured well slower than a smaller one is
measured again, and if the first and last full tilts differ by over 8% a
third decides. The raw measurement is written to
`~/.local/state/lookinglass/stick-<game>.txt`.

## Windows (plan, 2026-12-05)

Not built yet. Findings from the Windows machine:

**What the bridge needs from the OS.** Only `bt.rs` is Linux-specific:
- advertising, through the kernel's management socket
- loading the console's long-term key
- an LE L2CAP socket on the ATT channel
- raw HCI for single-packet reports
- the HCI monitor, for link stats

The controller protocol, our own ATT server, pairing and report streaming
(`proto.rs`, `session.rs`, the mapping in `pad.rs` / `kbm.rs`) don't depend on
Linux.

**Windows' own Bluetooth stack can't do it.** WinRT can run a GATT server and
advertise, but:
- it can't take a long-term key we got through the console's own key exchange
- it doesn't send raw ACL packets
- it doesn't let us choose the address or the full advertising data

**What can: our own HCI host on a USB adapter.** Switch the adapter's driver
to **WinUSB** (one-time, e.g. with Zadig or libwdi; no custom or signed
kernel driver) and talk HCI to it directly:
- HCI commands and events go over the control and interrupt endpoints.
- ACL data goes over the bulk endpoints.
- What we have to implement, all of it small for an LE-only peripheral:
  - reset and init
  - LE advertising parameters, data and enable
  - LE Connection Complete
  - L2CAP fixed channel 4 (ATT), with reassembly
  - answering LE Long Term Key Request with the stored key, which replaces
    "Load Long Term Keys"
  - Encryption Change and Disconnection Complete
  - Number of Completed Packets, for flow control and the stats the monitor
    channel gives on Linux
  - reject SMP on channel 6 if the console tries it
- Bumble (Google's userspace stack) does all of this on Windows the same way;
  it's a useful reference.
- The Realtek RTL8761B needs its firmware loaded after every power-up. Linux
  does this in the kernel; we'd do it ourselves. The files are
  `rtl8761bu_fw.bin` and `rtl8761bu_config.bin` from linux-firmware: either
  download them on first use, or the user points to them.

**Hardware catch on this PC.** It has one adapter, the Realtek RTL8761B
(`USB\VID_0BDA&PID_8771`), and the DualSense Edge is paired through it.
Once that adapter is on WinUSB, Windows has no Bluetooth: the DualSense would
have to use its USB cable, or a **second adapter** carries one of the two.
A second one is the clean setup; one with larger LE buffers would also lift
the ~90 reports/s cap (see *Known limits*).

**Input on Windows:**
- **DualSense:** HID (hidapi or Windows HID), including rumble and lights
  through output reports. This replaces evdev.
- **Keyboard and mouse:** Raw Input for movement and keys. Low-level hooks
  (`WH_KEYBOARD_LL` / `WH_MOUSE_LL`) swallow them while they're being sent,
  which replaces EVIOCGRAB. Clip and hide the cursor.

**Shape.** There's no privilege split to keep: WinUSB needs no admin after
the driver swap. So the bridge can run inside LookinGlass (a thread), or as
`lookinglass-pad.exe` behind the same line-JSON API on a named pipe. The
Controls menu then works unchanged.

**Order:**
1. Driver swap and HCI over WinUSB: reset, read the version, load the
   firmware.
2. Advertise, accept the console's connection, then ATT plus the
   existing `session.rs`.
3. Pairing and reconnect, using the LTK reply.
4. DualSense over HID.
5. Keyboard and mouse.

## Known limits

- The RTL8761B advertises 27-byte LE buffers: whole reports go via raw HCI,
  ~90 reports/s at the console's 5 ms link (a real controller does ~200/s).
  An adapter with larger LE buffers would remove that cap.
- Motion uses the 30-byte carrier format from notsosaelin/PicoSwitch2
  (Apache-2.0); the 40-byte form is only partly understood.
- The controller serial the console reads (flash 0x13002) is our own,
  made from the PC's Bluetooth address (`proto::serial`), not the real
  controller's serial the research notes use. Not yet tried on the console.
