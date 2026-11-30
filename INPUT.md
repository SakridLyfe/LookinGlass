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

## Input menu

```
Input ▸
  Send to console                      ✓      (hotkey, e.g. Ctrl+I)
  Switch 2 · Player 1 · 5 ms · 93/s           (status line)
  ──────────
  Controllers…                                opens the Controllers panel
  Console ▸  Connect / Wake · Pair new console… · Forget console
  Motion ▸   Gyro on · Invert pitch · Invert yaw · Sensitivity ▸ · Recenter
  Buttons ▸  Layout: Positional (Nintendo) / By label (A = A) · Swap A/B
  Keyboard & mouse ▸                          (phase 3)
  ──────────
  Saved for input profile "X"                 (gyro + buttons follow the profile)
```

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

1. **Service.** Port the prototype to Rust (`src/bin/lookinglass-pad.rs`),
   socket API, systemd unit and install step. Same behaviour as the script:
   single-packet reports, ≤1 in flight, wake on press, 30-byte motion
   carrier, bond file. LookinGlass overlay reads stats from the socket.
2. **Menu + single controller.** Input menu, Controllers panel with one slot,
   Identify, player number from the console, per-profile motion/button
   settings, rumble from the console to the DualSense (command 0x0A
   vibration data).
3. **Keyboard and mouse.** Grab devices exclusively while sending; mapping
   editor; mouse as gyro (relative mouse → yaw/pitch rates).
4. **Several controllers.** Each emulated Pro Controller needs its own
   Bluetooth identity. Test whether the RTL8761B can run several peripheral
   links with separate (random static) addresses from one adapter; otherwise
   one USB adapter per extra player.

## Known limits

- The RTL8761B advertises 27-byte LE buffers: whole reports go via raw HCI,
  ~90 reports/s at the console's 5 ms link (a real controller does ~200/s).
  An adapter with larger LE buffers would remove that cap.
- Motion uses the 30-byte carrier format from notsosaelin/PicoSwitch2
  (Apache-2.0); the 40-byte form is only partly understood.
