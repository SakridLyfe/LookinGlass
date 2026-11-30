#!/usr/bin/env python3
"""Switch 2 Pro Controller emulation test over this PC's own Bluetooth adapter.

Experimental. Makes the PC's Bluetooth adapter appear as a Nintendo Switch 2
Pro Controller (BLE) so a real Switch 2 can pair with it, then forwards a
DualSense (evdev) as its input. Its job is to answer one question first:
can a stock PC Bluetooth controller (here a Realtek RTL8761B) do this at all?
The known hurdle is that the console moves the link to a 5 ms connection
interval, below the 7.5 ms Bluetooth minimum.

How it works (no BlueZ GATT, which would put its own services at the low
handles the console addresses directly):
  - advertising:  kernel mgmt "Add Advertising" with the exact Nintendo bytes
  - GATT server:  our own ATT server on a raw L2CAP LE socket (CID 4), with
                  the real controller's handle layout (0x0001..0x0038)
  - pairing:      the reverse-engineered 0x15 handshake (fixed key B1,
                  LTK = A1 xor B1, B2 = AES-ECB(rev LTK, rev A2))
  - encryption:   the LTK is handed to the kernel with mgmt "Load Long Term
                  Keys" so it can answer the console's LTK request
  - diagnostics:  HCI monitor channel: connection interval, updates, LTK
                  request/reply, encryption, disconnect reasons

Protocol facts from ndeadly/switch2_controller_research and the espp
switch2_pro component (MIT), which credits zhantss/ESP32-BLE5-NSController-
Emulator (MIT).

Run as root:  sudo python3 tools/switch2_pair_test.py
Stop with Ctrl+C. On exit it removes the advertisement and restarts
bluetooth.service (Load Long Term Keys replaces the kernel's LE key list, so
a restart restores any other BLE devices' keys).
"""

import fcntl
import os
import collections
import socket
import termios
import struct
import subprocess
import sys
import threading
import time
import uuid as uuidlib

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

HCI_DEV = 0  # hci0
ADV_INSTANCE = 3
DEVICE_NAME = b"Pro Controller"
LOG_T0 = time.monotonic()


def log(*a):
    print(f"[{time.monotonic() - LOG_T0:8.3f}]", *a, flush=True)


def hx(b):
    return b.hex(" ")


# ---------------------------------------------------------------------------
# Pairing crypto
# ---------------------------------------------------------------------------

B1 = bytes.fromhex("5cf6ee792cdf05e1ba2b6325c41a5f10")


def derive_ltk(a1):
    return bytes(x ^ y for x, y in zip(a1, B1))


def confirm(ltk, a2):
    enc = Cipher(algorithms.AES(ltk[::-1]), modes.ECB()).encryptor()
    return enc.update(a2[::-1]) + enc.finalize()


def self_test():
    a1 = bytes.fromhex("3503e92982877124bea80c664615834b")
    a2 = bytes.fromhex("6fc6df8ad8fedf15bb8c15e91f320544")
    ltk = derive_ltk(a1)
    ok = ltk.hex() == "69f50750ae5874c504836f43820fdc5b" and confirm(ltk, a2).hex() == "134c97f511b9b6dd4d86fd40f536e9ed"
    log("pairing crypto self-test:", "PASS" if ok else "FAIL")
    return ok


# ---------------------------------------------------------------------------
# Kernel management interface (advertising, LTK)
# ---------------------------------------------------------------------------

class Mgmt:
    def __init__(self):
        self.s = socket.socket(socket.AF_BLUETOOTH, socket.SOCK_RAW, socket.BTPROTO_HCI)
        self.s.bind((0xFFFF, socket.HCI_CHANNEL_CONTROL))
        self.lock = threading.Lock()

    def cmd(self, opcode, params=b"", index=HCI_DEV):
        with self.lock:
            self.s.send(struct.pack("<HHH", opcode, index, len(params)) + params)
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                self.s.settimeout(max(0.01, deadline - time.monotonic()))
                try:
                    d = self.s.recv(1024)
                except socket.timeout:
                    break
                ev, idx, ln = struct.unpack_from("<HHH", d)
                if ev in (1, 2) and struct.unpack_from("<H", d, 6)[0] == opcode:
                    status = d[8]
                    return status, d[9:]
            return None, b""

    def read_info(self):
        st, r = self.cmd(0x0004)
        if st != 0:
            raise SystemExit(f"Read Controller Info failed: status {st} (run as root?)")
        addr = r[0:6]  # little-endian
        settings = struct.unpack_from("<I", r, 13)[0]
        return addr, settings

    def add_advertising(self, adv, scan_rsp):
        flags = 0x1  # connectable
        p = struct.pack("<BIHHBB", ADV_INSTANCE, flags, 0, 0, len(adv), len(scan_rsp)) + adv + scan_rsp
        return self.cmd(0x003E, p)

    def remove_advertising(self):
        return self.cmd(0x003F, bytes([ADV_INSTANCE]))

    def load_ltk(self, peer_le, peer_type, ltk):
        # mgmt_ltk_info: addr(6) type(1) key_type(1) central(1) enc_size(1) ediv(2) rand(8) val(16)
        # BDADDR_LE_PUBLIC=1 / RANDOM=2; key type 0x01 = authenticated legacy; central=0:
        # the key is used when we are the peripheral (responder).
        key = peer_le + bytes([peer_type, 0x01, 0x00, 16]) + struct.pack("<HQ", 0, 0) + ltk
        return self.cmd(0x0013, struct.pack("<H", 1) + key)


# ---------------------------------------------------------------------------
# HCI monitor: link-layer diagnostics
# ---------------------------------------------------------------------------

class Monitor(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        self.s = socket.socket(socket.AF_BLUETOOTH, socket.SOCK_RAW, socket.BTPROTO_HCI)
        self.s.bind((0xFFFF, socket.HCI_CHANNEL_MONITOR))
        self.interval_ms = 15.0
        self.peer = None  # (addr_le, type)
        # ACL TX timing: when each packet went to the adapter, and when the
        # adapter reported it sent over the air (Number of Completed Packets).
        self.tx_times = collections.defaultdict(collections.deque)  # handle -> send times
        self.le_handle = None
        self.tx_sizes = {}  # ACL payload size -> count, shows the kernel's fragment size
        self.tx_n = 0
        self.tx_delays = []
        self.tx_max_out = 0
        self.tx_last_log = time.monotonic()

    def run(self):
        while True:
            d = self.s.recv(4096)
            op, idx, ln = struct.unpack_from("<HHH", d)
            if idx != HCI_DEV:
                continue
            p = d[6:]
            try:
                if op == 3:
                    self.event(p)
                elif op == 2:
                    self.command(p)
                elif op == 4:
                    h = struct.unpack_from("<H", p)[0] & 0x0FFF
                    if h == self.le_handle:
                        self.tx_sizes[len(p) - 4] = self.tx_sizes.get(len(p) - 4, 0) + 1
                    q = self.tx_times[h]
                    q.append(time.monotonic())
                    if h == self.le_handle:
                        self.tx_n += 1
                        self.tx_max_out = max(self.tx_max_out, len(q))
            except Exception as e:  # never let diagnostics kill the test
                log("monitor parse error:", e)

    def command(self, p):
        opc = struct.unpack_from("<H", p)[0]
        names = {0x201A: "LTK reply", 0x201B: "LTK NEGATIVE reply", 0x2020: "conn-param reply",
                 0x2021: "conn-param NEGATIVE reply", 0x2013: "conn update (host)"}
        if opc in names:
            log(f"HCI cmd: {names[opc]}  {hx(p[3:])}")

    def in_flight(self):
        """Reports handed to the adapter but not yet sent over the air."""
        return len(self.tx_times.get(self.le_handle, ()))

    def event(self, p):
        ev = p[0]
        if ev == 0x13:
            now = time.monotonic()
            for i in range(p[2]):
                h, n = struct.unpack_from("<HH", p, 3 + 4 * i)
                q = self.tx_times[h & 0x0FFF]
                for _ in range(n):
                    if q:
                        t = q.popleft()
                        if h & 0x0FFF == self.le_handle:
                            self.tx_delays.append((now - t) * 1000)
                            STATS.adapter.append((now - t) * 1000)
            if now - self.tx_last_log >= 5 and self.tx_delays:
                d = sorted(self.tx_delays)
                log(f"ADAPTER: {self.tx_n / (now - self.tx_last_log):.0f} pkts/s handed over, "
                    f"time to send median {d[len(d) // 2]:.1f} ms max {d[-1]:.1f} ms, "
                    f"most in flight {self.tx_max_out}, packet sizes {dict(sorted(self.tx_sizes.items()))}")
                self.tx_sizes = {}
                self.tx_n = 0
                self.tx_delays = []
                self.tx_max_out = 0
                self.tx_last_log = now
        elif ev == 0x05:
            st, h, reason = struct.unpack_from("<BHB", p, 2)
            self.tx_times.pop(h, None)
            log(f"LINK: disconnected handle {h:#x} reason {reason:#04x} ({DISC.get(reason, '?')})")
        elif ev == 0x08:
            st, h, en = struct.unpack_from("<BHB", p, 2)
            log(f"LINK: encryption change handle {h:#x} status {st:#04x} enabled {en}")
        elif ev == 0x3E:
            sub = p[2]
            q = p[3:]
            if sub in (0x01, 0x0A):
                st, h, role, ptype = struct.unpack_from("<BHBB", q)
                paddr = q[5:11]
                off = 11 if sub == 0x01 else 23
                itv, lat, to = struct.unpack_from("<HHH", q, off)
                if st == 0:
                    self.interval_ms = STATS.link_ms = itv * 1.25
                    self.peer = (paddr, ptype)
                    self.le_handle = h
                log(f"LINK: connection complete status {st:#04x} role {'peripheral' if role else 'central'} "
                    f"peer {fmt_addr(paddr)} type {ADDR_T.get(ptype, ptype)} interval {itv * 1.25:.2f} ms "
                    f"latency {lat} timeout {to * 10} ms")
            elif sub == 0x03:
                st, h, itv, lat, to = struct.unpack_from("<BHHHH", q)
                if st == 0:
                    self.interval_ms = STATS.link_ms = itv * 1.25
                log(f"LINK: connection update status {st:#04x} interval {itv * 1.25:.2f} ms latency {lat} timeout {to * 10} ms"
                    + ("   <-- 5 ms sub-spec interval accepted" if st == 0 and itv < 6 else ""))
            elif sub == 0x05:
                h, rnd, ediv = struct.unpack_from("<HQH", q)
                log(f"LINK: LTK request ediv {ediv:#x} rand {rnd:#x}")
            elif sub == 0x06:
                h, mn, mx, lat, to = struct.unpack_from("<HHHHH", q)
                log(f"LINK: remote conn-param request {mn * 1.25:.2f}-{mx * 1.25:.2f} ms latency {lat} timeout {to * 10} ms")
            elif sub == 0x0C:
                st, h, tx, rx = struct.unpack_from("<BHBB", q)
                log(f"LINK: PHY update status {st:#04x} tx {tx} rx {rx}")
            elif sub == 0x07:
                h, mtx, ttx, mrx, trx = struct.unpack_from("<HHHHH", q)
                log(f"LINK: data length tx {mtx} rx {mrx}")


DISC = {0x08: "supervision timeout", 0x13: "remote user terminated", 0x16: "local host terminated",
        0x3B: "unacceptable connection parameters", 0x3D: "MIC failure", 0x3E: "failed to establish",
        0x22: "LL response timeout", 0x28: "instant passed", 0x1A: "unsupported remote feature",
        0x06: "PIN or key missing", 0x05: "authentication failure"}
ADDR_T = {0: "public", 1: "random", 2: "public-identity", 3: "random-identity"}


# Report rate on this adapter (RTL8761B): it advertises 27-byte LE buffers, so
# the kernel splits each 63-byte report into 3 packets and the console takes one
# packet per connection event, about 60 reports/s at 5 ms. Tried and rejected:
#   - 20-byte reports that fit one packet: the console ignores them.
# What works (the default): handing the adapter each whole 70-byte packet over
# a raw HCI socket. It takes them, ~90 reports/s instead of ~60, steady timing.
# --split goes back to letting the kernel split them.
RAW_ACL = "--split" not in sys.argv


class Stats:
    """Controller numbers for LookinGlass's performance overlay.

    Written a few times a second to $XDG_RUNTIME_DIR/lookinglass-controller.stats
    of the user who ran sudo, as "key value..." lines."""

    def __init__(self):
        self.adapter = collections.deque(maxlen=200)  # ms each packet waited in the adapter
        self.wait = collections.deque(maxlen=60)      # ms from a button press to its report going to the adapter
        self.sent = collections.deque()               # send times, for reports/s
        self.streaming = False
        self.link_ms = 0.0
        self.input = "none"
        uid = int(os.environ.get("SUDO_UID", os.getuid()))
        self.uid = uid
        self.path = f"/run/user/{uid}/lookinglass-controller.stats"

    def report_sent(self):
        now = time.monotonic()
        self.sent.append(now)
        while self.sent and now - self.sent[0] > 1.0:
            self.sent.popleft()

    def publish_forever(self):
        while True:
            time.sleep(0.2)
            now = time.monotonic()
            while self.sent and now - self.sent[0] > 1.0:
                self.sent.popleft()
            text = (
                f"t {time.time():.3f}\n"
                f"connected {int(self.streaming)}\n"
                f"link_ms {self.link_ms:.2f}\n"
                f"rate {len(self.sent)}\n"
                f"mode {'single' if RAW_ACL else 'split'}\n"
                f"input {self.input}\n"
                "adapter " + " ".join(f"{v:.2f}" for v in list(self.adapter)) + "\n"
                "wait " + " ".join(f"{v:.2f}" for v in list(self.wait)) + "\n"
            )
            try:
                tmp = self.path + ".tmp"
                with open(tmp, "w") as f:
                    f.write(text)
                os.chmod(tmp, 0o644)
                os.chown(tmp, self.uid, -1)
                os.replace(tmp, self.path)
            except OSError:
                pass

    def remove(self):
        try:
            os.unlink(self.path)
        except OSError:
            pass


STATS = Stats()


class RawAcl:
    """Send ATT notifications as single ACL packets straight to the adapter,
    instead of letting the kernel split them to the advertised 27 bytes."""

    def __init__(self):
        self.s = socket.socket(socket.AF_BLUETOOTH, socket.SOCK_RAW, socket.BTPROTO_HCI)
        self.s.bind((HCI_DEV,))
        self.warned = False

    def notify(self, conn_handle, att_handle, value):
        att = b"\x1b" + struct.pack("<H", att_handle) + value
        l2 = struct.pack("<HH", len(att), 0x0004) + att
        pkt = b"\x02" + struct.pack("<HH", conn_handle & 0x0FFF, len(l2)) + l2
        try:
            self.s.send(pkt)
            return True
        except OSError as e:
            if not self.warned:
                self.warned = True
                log("raw ACL send failed:", e)
            return False


def fmt_addr(le):
    return ":".join(f"{b:02X}" for b in le[::-1])


# ---------------------------------------------------------------------------
# GATT database with the real Pro Controller 2 handle layout
# ---------------------------------------------------------------------------

R, WNR, W, N = 0x02, 0x04, 0x08, 0x10


def u(s):
    if isinstance(s, int):
        return struct.pack("<H", s)
    return uuidlib.UUID(s).bytes[::-1]


REPORT_RATE = "679d5510-5a24-4dee-9557-95df80486ecb"
RSP_DESC = "b746df8c-f358-495b-9cd2-e3bbeda4f979"
SERVICES = [
    ("00c5af5d-1964-4e30-8f51-1956f96bd280", [
        ("00c5af5d-1964-4e30-8f51-1956f96bd281", R, []),
        ("00c5af5d-1964-4e30-8f51-1956f96bd282", W, []),
        ("00c5af5d-1964-4e30-8f51-1956f96bd283", R, []),
    ]),
    ("ab7de9be-89fe-49ad-828f-118f09df7fd0", [
        ("ab7de9be-89fe-49ad-828f-118f09df7fd2", R | N, [REPORT_RATE]),   # 0x000a common input
        ("7492866c-ec3e-4619-8258-32755ffcc0f8", R | N, [REPORT_RATE]),   # 0x000e Pro 2 input
        ("cc483f51-9258-427d-a939-630c31f72b05", WNR, []),                # 0x0012 vibration
        ("649d4ac9-8eb7-4e6c-af44-1ea54fe5f005", WNR, []),                # 0x0014 command
        ("3dacbc7e-6955-40b5-8eaf-6f9809e8b379", WNR, []),                # 0x0016 vibration+command
        ("4147423d-fdae-4df7-a4f7-d23e5df59f8d", WNR, []),                # 0x0018 firmware update
        ("c765a961-d9d8-4d36-a20a-5315b111836a", N, [RSP_DESC]),          # 0x001a response 1
        ("506d9f7d-4278-4e95-a549-326ba77657e0", N, [RSP_DESC]),          # 0x001e response 2
        ("d3bd69d2-841c-4241-ab15-f86f406d2a80", N, [RSP_DESC]),          # 0x0022
        ("ab7de9be-89fe-49ad-828f-118f09df7fde", R | N, [REPORT_RATE]),   # 0x0026
        ("ab7de9be-89fe-49ad-828f-118f09df7fdf", WNR, []),                # 0x002a
        ("cc483f51-9258-427d-a939-630c31f72b06", WNR, []),                # 0x002c headset audio out
        ("7492866c-ec3e-4619-8258-32755ffcc0f9", R | N, [REPORT_RATE]),   # 0x002e headset audio in
        ("3dacbc7e-6955-40b5-8eaf-6f9809e8b380", WNR, []),                # 0x0032
    ]),
    (0x1800, [(0x2A00, R, []), (0x2A01, R, [])]),
    (0x1801, []),
]


class Attr:
    def __init__(self, h, typ, value=b"", end=None):
        self.h, self.type, self.value, self.end = h, typ, value, end


def build_db():
    attrs, h = [], 1
    for suuid, chars in SERVICES:
        svc = Attr(h, u(0x2800), u(suuid))
        attrs.append(svc)
        h += 1
        for cuuid, props, descs in chars:
            vh = h + 1
            attrs.append(Attr(h, u(0x2803), bytes([props]) + struct.pack("<H", vh) + u(cuuid)))
            val = b""
            if cuuid == 0x2A00:
                val = DEVICE_NAME
            elif cuuid == 0x2A01:
                val = struct.pack("<H", 0x03C4)
            attrs.append(Attr(vh, u(cuuid), val))
            h = vh + 1
            if props & N:
                attrs.append(Attr(h, u(0x2902), b"\x00\x00"))
                h += 1
            for d in descs:
                attrs.append(Attr(h, u(d), b""))
                h += 1
        svc.end = h - 1
    return attrs


DB = build_db()
H = {a.h: a for a in DB}
# Sanity-check against the published handle map.
assert H[0x000E].type == u("7492866c-ec3e-4619-8258-32755ffcc0f8")
assert H[0x0016].type == u("3dacbc7e-6955-40b5-8eaf-6f9809e8b379")
assert H[0x001E].type == u("506d9f7d-4278-4e95-a549-326ba77657e0")
assert H[0x0032].type == u("3dacbc7e-6955-40b5-8eaf-6f9809e8b380")
assert H[0x0033].type == u(0x2800) and H[0x0033].value == u(0x1800)
assert DB[-1].h == 0x0038

INPUT_H, CMD_H, VIBCMD_H, RSP1_H, RSP2_H = 0x000E, 0x0014, 0x0016, 0x001A, 0x001E

# Service-1 values. The console reads these two by type first thing on every
# connection; with the real values it skips discovery and goes straight to
# commands (fresh pairing and reconnect alike). Empty values push it into a
# discovery fallback that a console which already knows the controller
# rejects. 281 is the same on every controller; 283 is a per-device ID (this
# one belongs to the Pro Controller 2 whose flash we also reproduce). From
# ndeadly's decrypted captures.
H[0x0003].value = bytes.fromhex("04000500010100")
H[0x0007].value = bytes.fromhex("443dd015f89e932e")
# A real controller reports the declaration handle (0x0002 / 0x0006) in its
# Read By Type reply for these two; copy that exactly.
READ_BY_TYPE_HANDLE = {0x0003: 0x0002, 0x0007: 0x0006}

# Flash blocks the console reads during bring-up (captured from a real Pro Controller 2).
FLASH = {
    0x013000: bytes([0x01, 0x00, 0x48, 0x45, 0x4a, 0x37, 0x31, 0x30, 0x30, 0x31, 0x31, 0x32, 0x31, 0x32, 0x34, 0x37,
                     0x00, 0x00, 0x7e, 0x05, 0x69, 0x20, 0x01, 0x06, 0x01, 0x23, 0x23, 0x23, 0xa0, 0xa0, 0xa0, 0xe6,
                     0xe6, 0xe6, 0x32, 0x32, 0x32]) + b"\xff" * 27,
    0x013040: bytes.fromhex("3be0d341c6606abc4dd7a2bb711edd37"),
    0x013080: bytes.fromhex("01add99a555665a0000aa0000ae2200ee2200e9aadd99aadd90aa5500aa5502ff6622ff6620affffb367832e665e3a065f") + b"\xff" * 15,
    0x0130C0: bytes.fromhex("01add99a555665a0000aa0000ae2200ee2200e9aadd99aadd90aa5500aa5502ff6622ff6620affff2c0884d165632a2662") + b"\xff" * 15,
    0x013100: bytes(12) + bytes.fromhex("a6f262bda800083d2fed2041"),
}
assert len(FLASH[0x013000]) == 64 and len(FLASH[0x013080]) == 64 and len(FLASH[0x0130C0]) == 64
assert len(FLASH[0x013100]) == 24

# Reply to command 0x11/0x03 (late init), exactly as a real Pro Controller 2.
BLOB_11_03 = bytes([0x01, 0x20, 0x03, 0x00, 0x00, 0x0a, 0xe8, 0x1c, 0x3b, 0x79, 0x7d, 0x8b, 0x3a, 0x0a, 0xe8,
                    0x9c, 0x42, 0x58, 0xa0, 0x0b, 0x42, 0x0a, 0xe8, 0x9c, 0x41, 0x58, 0xa0, 0x0b, 0x41])
assert len(BLOB_11_03) == 29


def flash_read(addr, n):
    out = bytearray()
    for a in range(addr, addr + n):
        b = 0xFF
        for base, blk in FLASH.items():
            if base <= a < base + len(blk):
                b = blk[a - base]
        out.append(b)
    return bytes(out)


# ---------------------------------------------------------------------------
# Input: DualSense (evdev) -> Pro Controller 2 report
# ---------------------------------------------------------------------------

class Pad:
    """Latest controller state, as the 63-byte Pro Controller 2 report body."""
    # evdev code -> (report byte, bit). Positional Nintendo layout:
    # Cross (south) = B, Circle (east) = A, Triangle (north) = X, Square (west) = Y.
    BUTTONS = {304: (2, 0x01), 305: (2, 0x02), 307: (2, 0x08), 308: (2, 0x04),
               311: (2, 0x10), 313: (2, 0x20), 315: (2, 0x40), 318: (2, 0x80),
               310: (3, 0x10), 312: (3, 0x20), 314: (3, 0x40), 317: (3, 0x80),
               316: (4, 0x01)}
    TOUCHPAD_CLICK = 272  # -> Capture

    def __init__(self):
        self.b = bytearray(5)
        self.axes = {0: 128, 1: 128, 3: 128, 4: 128}
        self.hat = [0, 0]
        self.lock = threading.Lock()
        self.changed = threading.Condition()
        self.changes = 0
        self.pressed = 0  # button-down count (wake trigger)
        self.press_t = None  # evdev time of the oldest button/d-pad change not yet sent
        self.sent_press = None

    def reset(self):
        """Neutral state: nothing held, sticks centred."""
        with self.lock:
            self.b[:] = bytes(5)
            self.axes.update({0: 128, 1: 128, 3: 128, 4: 128})
            self.hat[:] = [0, 0]
        with self.changed:
            self.changes += 1
            self.changed.notify_all()

    def handle(self, typ, code, val, touchpad=False, ts=None):
        with self.lock:
            if ts is not None and self.press_t is None and (typ == 1 or (typ == 3 and code in (16, 17))):
                self.press_t = ts
            if typ == 1 and val == 1 and (code in self.BUTTONS or (touchpad and code == self.TOUCHPAD_CLICK)):
                self.pressed += 1
            if typ == 1:
                if touchpad:
                    if code == self.TOUCHPAD_CLICK:
                        self._bit(4, 0x02, val)
                elif code in self.BUTTONS:
                    self._bit(*self.BUTTONS[code], val)
            elif typ == 3 and not touchpad:
                if code in self.axes:
                    self.axes[code] = val
                elif code == 16:
                    self.hat[0] = val
                elif code == 17:
                    self.hat[1] = val
            self.changes += 1
        with self.changed:
            self.changed.notify_all()

    def _bit(self, byte, mask, on):
        if on:
            self.b[byte] |= mask
        else:
            self.b[byte] &= ~mask & 0xFF

    def report(self, counter, features):
        with self.lock:
            self.sent_press, self.press_t = self.press_t, None
            r = bytearray(63)
            r[0] = counter & 0xFF
            r[1] = (9 << 2) | 0x01  # battery full, external power
            r[2], r[3], r[4] = self.b[2], self.b[3], self.b[4]
            hx_, hy = self.hat
            r[3] = (r[3] & 0xF0) | (0x01 if hy > 0 else 0) | (0x02 if hx_ > 0 else 0) | (0x04 if hx_ < 0 else 0) | (0x08 if hy < 0 else 0)

            def stick(off, x, y, cal):
                xv = cal_axis(norm(x), cal[0], cal[2], cal[4])
                yv = cal_axis(-norm(y), cal[1], cal[3], cal[5])  # evdev: down = +; Switch: up = +
                r[off] = xv & 0xFF
                r[off + 1] = ((yv & 0x0F) << 4) | ((xv >> 8) & 0x0F)
                r[off + 2] = (yv >> 4) & 0xFF

            stick(5, self.axes[0], self.axes[1], CAL_LEFT)
            stick(8, self.axes[3], self.axes[4], CAL_RIGHT)
            r[0x0B] = 0x38 if features & 0x20 else 0x30
            if features & 0x04:
                r[0x0E] = 0x28  # motion block present (left zero)
            return bytes(r)


def decode_cal(b):
    """9-byte stick calibration -> (cx, cy, x+, y+, x-, y-), 12-bit values."""
    v = []
    for i in range(0, 9, 3):
        v.append(b[i] | (b[i + 1] & 0x0F) << 8)
        v.append(b[i + 1] >> 4 | b[i + 2] << 4)
    return tuple(v)


# The calibration this "controller" reports (flash 0x130A8 / 0x130E8): the
# console maps raw values through it, so we must too, or the sticks sit off
# centre and reach different distances in each direction.
CAL_LEFT = decode_cal(FLASH[0x013080][0x28:0x31])
CAL_RIGHT = decode_cal(FLASH[0x0130C0][0x28:0x31])
DEADZONE = 0.05


def norm(v):
    """DualSense axis 0..255 -> -1..1 with a small radial-ish deadzone."""
    x = (v - 127.5) / 127.5
    if abs(x) < DEADZONE:
        return 0.0
    return max(-1.0, min(1.0, (abs(x) - DEADZONE) / (1 - DEADZONE))) * (1 if x > 0 else -1)


def cal_axis(x, centre, plus, minus):
    out = centre + x * (plus if x > 0 else minus)
    return max(0, min(4095, round(out)))


def find_event_nodes():
    found = []
    for e in sorted(os.listdir("/sys/class/input")):
        if not e.startswith("event"):
            continue
        try:
            name = open(f"/sys/class/input/{e}/device/name").read().strip()
        except OSError:
            continue
        if "DualSense" in name and "Motion" not in name:
            found.append((f"/dev/input/{e}", name, "Touchpad" in name))
    return found


def input_thread(path, touchpad, pad):
    fmt = "llHHi"
    sz = struct.calcsize(fmt)
    try:
        with open(path, "rb", buffering=0) as f:
            while True:
                d = f.read(sz)
                if not d:
                    return
                sec, usec, typ, code, val = struct.unpack(fmt, d)
                pad.handle(typ, code, val, touchpad, sec + usec / 1e6)
    except OSError:
        pass  # controller went away (Bluetooth disconnect)
    finally:
        log(f"input: {path} closed")
        pad.reset()


def input_watcher(pad):
    """Pick up the DualSense whenever it (re)appears, e.g. after it disconnects."""
    active = {}
    first = True
    while True:
        for path, name, tp in find_event_nodes():
            t = active.get(path)
            if t is None or not t.is_alive():
                t = threading.Thread(target=input_thread, args=(path, tp, pad), daemon=True)
                t.start()
                active[path] = t
                try:
                    phys = open(f"/sys/class/input/{os.path.basename(path)}/device/phys").read()
                except OSError:
                    phys = ""
                if not tp:
                    STATS.input = "USB" if phys.startswith("usb") else "Bluetooth"
                log(f"input: {name} ({path}, {STATS.input})")
        if first and not active:
            log("input: no DualSense yet; streaming a neutral controller until one appears")
        first = False
        time.sleep(1)


# ---------------------------------------------------------------------------
# ATT server + controller protocol for one connection
# ---------------------------------------------------------------------------

class Session:
    def __init__(self, sock, peer, mgmt, monitor, pad, local_le):
        self.s, self.peer, self.mgmt, self.mon, self.pad, self.local = sock, peer, mgmt, monitor, pad, local_le
        self.mtu = 23
        self.raw = RawAcl() if RAW_ACL else None
        self.slock = threading.Lock()
        self.cccd = {}
        self.stage = 0
        self.ltk = None
        self.features = 0
        self.mask = 0
        self.alive = True
        self.streaming = False
        self.sent = 0

    # --- transport
    def send(self, pdu):
        with self.slock:
            try:
                self.s.send(pdu)
                return True
            except (BlockingIOError, InterruptedError):
                return False
            except OSError as e:
                if self.alive:
                    log("send failed:", e)
                self.alive = False
                return False

    def notify(self, handle, value):
        if len(value) > self.mtu - 3 and not getattr(self, "_mtu_warned", False):
            self._mtu_warned = True
            log(f"note: sending {len(value)}-byte notification before an MTU exchange (MTU {self.mtu})")
        return self.send(b"\x1b" + struct.pack("<H", handle) + value)

    def error(self, req, handle, code):
        self.send(struct.pack("<BBHB", 0x01, req, handle, code))

    # --- ATT
    def run(self):
        threading.Thread(target=self.stream, daemon=True).start()
        while self.alive:
            try:
                p = self.s.recv(1024)
            except OSError as e:
                log("connection ended:", e)
                break
            if not p:
                log("connection closed")
                break
            self.att(p)
        self.alive = False

    def att(self, p):
        op = p[0]
        if op not in (0x52, 0x1E):
            log(f"ATT <- {hx(p[:12])}{' …' if len(p) > 12 else ''}")
        if op == 0x02:  # Exchange MTU
            client = struct.unpack_from("<H", p, 1)[0]
            self.mtu = min(client, 512)
            self.send(struct.pack("<BH", 0x03, 512))
            log(f"ATT: MTU {client} -> {self.mtu}")
        elif op == 0x10:  # Read By Group Type (service discovery)
            start, end = struct.unpack_from("<HH", p, 1)
            typ = p[5:]
            ents = [a for a in DB if start <= a.h <= end and a.type == typ and a.end is not None]
            self.list_rsp(0x11, 0x10, start, ents, lambda a: struct.pack("<HH", a.h, a.end) + a.value)
            log(f"ATT: discover services from {start:#06x}")
        elif op == 0x08:  # Read By Type
            start, end = struct.unpack_from("<HH", p, 1)
            typ = p[5:]
            ents = [a for a in DB if start <= a.h <= end and a.type == typ]
            self.list_rsp(0x09, 0x08, start, ents,
                          lambda a: struct.pack("<H", READ_BY_TYPE_HANDLE.get(a.h, a.h)) + a.value[: self.mtu - 4])
        elif op == 0x04:  # Find Information
            start, end = struct.unpack_from("<HH", p, 1)
            ents = [a for a in DB if start <= a.h <= end]
            if not ents:
                return self.error(0x04, start, 0x0A)
            fmt16 = len(ents[0].type) == 2
            out = bytearray([0x05, 1 if fmt16 else 2])
            for a in ents:
                if (len(a.type) == 2) != fmt16 or len(out) + 2 + len(a.type) > self.mtu:
                    break
                out += struct.pack("<H", a.h) + a.type
            self.send(bytes(out))
        elif op == 0x06:  # Find By Type Value
            start, end, typ = struct.unpack_from("<HHH", p, 1)
            val = p[7:]
            ents = [a for a in DB if start <= a.h <= end and a.type == u(typ) and a.value == val and a.end]
            if not ents:
                return self.error(0x06, start, 0x0A)
            self.send(b"\x07" + b"".join(struct.pack("<HH", a.h, a.end) for a in ents[: (self.mtu - 1) // 4]))
        elif op in (0x0A, 0x0C):  # Read / Read Blob
            h = struct.unpack_from("<H", p, 1)[0]
            off = struct.unpack_from("<H", p, 3)[0] if op == 0x0C else 0
            a = H.get(h)
            if not a:
                return self.error(op, h, 0x01)
            v = self.cccd.get(h, a.value) if a.type == u(0x2902) else a.value
            if h == INPUT_H:
                v = self.pad.report(0, self.features)
            self.send(bytes([op + 1]) + v[off: off + self.mtu - 1])
            log(f"ATT: read {h:#06x} -> {len(v)} bytes")
        elif op in (0x12, 0x52):  # Write Request / Write Command
            h = struct.unpack_from("<H", p, 1)[0]
            v = p[3:]
            if op == 0x12:
                self.send(b"\x13")
            self.write(h, v)
        elif op == 0x1E:  # Handle Value Confirmation
            pass
        elif op & 0x40:  # commands never get errors
            log(f"ATT: unhandled command {op:#04x}")
        else:
            log(f"ATT: unsupported request {op:#04x} {hx(p)}")
            self.error(op, 0, 0x06)

    def list_rsp(self, rsp_op, req_op, start, ents, enc):
        if not ents:
            return self.error(req_op, start, 0x0A)
        first = enc(ents[0])
        out = bytearray([rsp_op, len(first)])
        for a in ents:
            e = enc(a)
            if len(e) != len(first) or len(out) + len(e) > self.mtu:
                break
            out += e
        self.send(bytes(out))

    def write(self, h, v):
        a = H.get(h)
        if a is not None and a.type == u(0x2902):
            self.cccd[h] = v
            log(f"ATT: notifications {'ON' if v[:1] != b'\x00' else 'off'} for {h - 1:#06x}")
            if h == INPUT_H + 1:
                self.streaming = STATS.streaming = v[:1] != b"\x00"
                log("*** console subscribed to input reports: streaming", "ON" if self.streaming else "off")
            return
        if h == CMD_H:
            return self.command(False, v)
        if h == VIBCMD_H:
            if len(v) < 33 + 8:
                return log(f"short vib+cmd write {hx(v)}")
            return self.command(True, v[33:])
        if h == 0x0012:
            return  # rumble data
        log(f"ATT: write {h:#06x} {hx(v[:40])}")

    # --- controller protocol
    def respond(self, via_vib, cmd, transport, sub, payload=b""):
        hdr = bytes([cmd, 0x01, transport, sub, 0x10, 0x78, 0, 0])
        if via_vib:
            self.notify(RSP2_H, bytes(14) + hdr + payload)
        else:
            self.notify(RSP1_H, hdr + payload)

    def command(self, via_vib, d):
        if len(d) < 8:
            return log(f"short command {hx(d)}")
        cmd, transport, sub, pl = d[0], d[2], d[3], d[8:]
        log(f"CMD {cmd:#04x}/{sub:#04x} {hx(pl[:24])}")
        R_ = lambda payload=b"": self.respond(via_vib, cmd, transport, sub, payload)
        if cmd == 0x15:
            return self.pairing(sub, pl, R_)
        if cmd == 0x02 and len(pl) >= 8:  # flash read
            n = pl[0]
            addr = struct.unpack_from("<I", pl, 4)[0]
            R_(bytes([n, 0, 0, 0]) + pl[4:8] + flash_read(addr, n))
        elif cmd == 0x07:
            R_(b"\x00")
        elif cmd == 0x16:
            R_(bytes(24))
        elif cmd == 0x11:
            R_(bytes([1, 0, 0, 0]) if sub == 0x01 else BLOB_11_03)
        elif cmd == 0x18:
            R_(bytes.fromhex("000040f000006000") if sub == 0x01 else b"")
        elif cmd == 0x0C:
            if pl:
                if sub == 0x02:
                    self.mask = self.features = pl[0]
                elif sub == 0x04:
                    self.features |= pl[0] & self.mask
                elif sub == 0x05:
                    self.features &= ~pl[0] & 0xFF
            log(f"features now {self.features:#04x}")
            R_(bytes(4))
        elif cmd == 0x10:
            R_(bytes.fromhex("020104020c00000000020300"))
        elif cmd == 0x01 and sub == 0x0C:
            R_(bytes.fromhex("6112500d"))
        else:
            R_()

    def pairing(self, sub, pl, R_):
        if sub == 0x01 and len(pl) >= 8:
            self.host = pl[2:8]
            self.stage = 1
            log(f"PAIR 1/4: console identity {fmt_addr(self.host)}; replying with ours {fmt_addr(self.local)}")
            R_(bytes([0x01, 0x04, 0x01]) + self.local)
        elif sub == 0x04 and len(pl) >= 17 and self.stage >= 1:
            self.ltk = derive_ltk(pl[1:17])
            self.stage = 2
            R_(b"\x01" + B1)
            log("PAIR 2/4: key exchange done, LTK derived")
            self.install_ltk()
        elif sub == 0x02 and len(pl) >= 17 and self.stage >= 2:
            self.stage = 3
            R_(b"\x01" + confirm(self.ltk, pl[1:17]))
            log("PAIR 3/4: challenge answered")
        elif sub == 0x03 and self.stage >= 3:
            R_(b"\x01")
            log("PAIR 4/4: *** pairing finalised *** (console should now encrypt the link)")
            save_bond(self.peer[0], self.peer[1], self.host, self.ltk)
        else:
            log(f"PAIR: unexpected sub {sub:#04x} at stage {self.stage}")
            R_()

    def install_ltk(self):
        addr, typ = self.peer
        # socket addr type: 1 = LE public, 2 = LE random
        st, _ = self.mgmt.load_ltk(addr, typ, self.ltk)
        if st == 0:
            log(f"LTK loaded into the kernel for {fmt_addr(addr)} ({'public' if typ == 1 else 'random'})")
        else:
            log(f"!!! Load Long Term Keys failed, status {st:#04x}"
                + (" (the console connected from a private address; needs another approach)" if typ == 2 else ""))

    # --- input streaming
    def free_space(self):
        """Free send-buffer space (Bluetooth sockets report free space for TIOCOUTQ)."""
        try:
            return struct.unpack("i", fcntl.ioctl(self.s.fileno(), termios.TIOCOUTQ, b"\0" * 4))[0]
        except OSError:
            return -1

    def stream(self):
        """Send the newest state, never a backlog.

        A report is sent immediately when the input changes, and otherwise once
        per connection interval. If the previous reports haven't left the
        adapter yet, this one is skipped rather than queued (the next send
        carries the newer state anyway), so input never waits behind stale
        reports."""
        counter = 0
        skipped = 0
        last_log = time.monotonic()
        seen = -1
        max_free = 0
        per_pkt = None  # buffer space one queued report takes
        queued = 0
        pending = False
        while self.alive:
            itv = max(5.0, self.mon.interval_ms) / 1000
            with self.pad.changed:
                if self.pad.changes == seen and not pending:
                    self.pad.changed.wait(itv)
            seen = self.pad.changes
            if not self.streaming:
                continue
            free = self.free_space()
            max_free = max(max_free, free)
            queued = (max_free - free) // per_pkt if per_pkt else 0
            # The adapter takes up to ~8 packets into its own buffers and sends
            # one per connection event, so anything queued there is stale by the
            # time it goes out (240 ms at 30 ms intervals). Keep at most one
            # report in the adapter; the next send carries the newer state.
            if queued >= 1 or self.mon.in_flight() >= 1:
                skipped += 1
                pending = True  # retry as soon as the adapter frees up
                time.sleep(0.001)
                continue
            pending = False
            rpt = self.pad.report(counter, self.features)
            if self.raw and self.mon.le_handle is not None:
                ok = self.raw.notify(self.mon.le_handle, INPUT_H, rpt)
            else:
                ok = self.notify(INPUT_H, rpt)
            if ok:
                counter += 1
                self.sent += 1
                STATS.report_sent()
                if self.pad.sent_press is not None:
                    STATS.wait.append(max(0.0, (time.time() - self.pad.sent_press) * 1000))
                if per_pkt is None:
                    used = max_free - self.free_space()
                    if used > 0:
                        per_pkt = used
                        log(f"one queued report uses {per_pkt} B of the send buffer")
            else:
                skipped += 1
            now = time.monotonic()
            if now - last_log > 5:
                log(f"streaming: {self.sent} sent, {skipped} retries (adapter busy), {queued} waiting, "
                    f"link interval {self.mon.interval_ms:.2f} ms")
                last_log = now


# ---------------------------------------------------------------------------
# Bond: the console we paired with and the shared key, so it can reconnect
# without pairing again (a real controller keeps this in its flash).
# ---------------------------------------------------------------------------

def bond_path():
    home = os.path.expanduser("~" + os.environ.get("SUDO_USER", ""))
    return os.path.join(home, ".config", "lookinglass", "switch2_bond.json")


def save_bond(peer_le, peer_type, host_le, ltk):
    import json
    path = bond_path()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        json.dump({"console": fmt_addr(peer_le), "type": peer_type, "host": host_le.hex(), "ltk": ltk.hex()}, f)
    uid, gid = int(os.environ.get("SUDO_UID", 0)), int(os.environ.get("SUDO_GID", 0))
    if uid:
        os.chown(path, uid, gid)
    log(f"bond saved to {path}")


def load_bond():
    import json
    try:
        d = json.load(open(bond_path()))
    except (OSError, ValueError):
        return None
    return (bytes.fromhex(d["console"].replace(":", ""))[::-1], d["type"], bytes.fromhex(d["host"]), bytes.fromhex(d["ltk"]))


def main():
    if os.geteuid() != 0:
        raise SystemExit("Run as root: sudo python3 " + sys.argv[0])
    if not self_test():
        raise SystemExit(1)
    mgmt = Mgmt()
    local_le, settings = mgmt.read_info()
    log(f"adapter hci{HCI_DEV} {fmt_addr(local_le)} settings {settings:#x}")
    if not settings & (1 << 9):
        raise SystemExit("LE is not enabled on the adapter")

    mon = Monitor()
    mon.start()

    pad = Pad()
    threading.Thread(target=STATS.publish_forever, daemon=True).start()
    threading.Thread(target=input_watcher, args=(pad,), daemon=True).start()

    # ATT server first, so it is ours (not bluetoothd's) when the console connects.
    srv = socket.socket(socket.AF_BLUETOOTH, socket.SOCK_SEQPACKET, socket.BTPROTO_L2CAP)
    srv.bind((fmt_addr(local_le), 0, 4, socket.BDADDR_LE_PUBLIC))
    srv.listen(1)

    mfr = bytearray.fromhex("5305010003 7e05 6920 0001 00 000000000000 0f 00000000000000".replace(" ", ""))
    assert len(mfr) == 26
    bond = None if "--pair" in sys.argv else load_bond()
    if bond:
        peer_le, peer_type, host_le, ltk = bond
        st, _ = mgmt.load_ltk(peer_le, peer_type, ltk)
        log(f"bonded to console {fmt_addr(peer_le)}: key loaded (status {st:#04x}); advertising to reconnect")
        mfr[0x0C:0x12] = host_le  # the console's identity address marks a reconnect
    else:
        log("no saved bond (or --pair): advertising for a new pairing")
    scan = bytes([len(DEVICE_NAME) + 1, 0x09]) + DEVICE_NAME

    def advertise(wake):
        m = bytearray(mfr)
        if wake:
            # "A button was pressed": the console connects to this, and wakes
            # from sleep for it. Only sent after a real button press, like a
            # real controller; sending it constantly keeps waking the console.
            m[0x0B] = 0x81
        adv = bytes([2, 0x01, 0x06, len(m) + 1, 0xFF]) + bytes(m)
        st, _ = mgmt.add_advertising(adv, scan)
        if st != 0:
            raise SystemExit(f"Add Advertising failed: status {st:#04x}")

    advertise(False)
    if bond:
        log("advertising as a paired Switch 2 Pro Controller (passive).")
        log("    Press a DualSense button to connect / wake the console.")
    else:
        log("advertising as a Switch 2 Pro Controller. On the Switch 2 open:")
        log("    Controllers > Pair New Controllers   (then wait here)")

    connected = threading.Event()

    def wake_on_press():
        """While disconnected, a button press sends the wake signal for 10 s."""
        seen = pad.pressed
        while True:
            time.sleep(0.05)
            if not bond or connected.is_set() or pad.pressed == seen:
                seen = pad.pressed
                continue
            seen = pad.pressed
            log("button pressed while disconnected: sending the wake/connect signal for 10 s")
            advertise(True)
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline and not connected.is_set():
                time.sleep(0.05)
            advertise(False)
            seen = pad.pressed

    threading.Thread(target=wake_on_press, daemon=True).start()

    try:
        while True:
            conn, addr = srv.accept()
            connected.set()
            peer_le = bytes.fromhex(addr[0].replace(":", ""))[::-1]
            peer_type = addr[3] if len(addr) > 3 else 1
            log(f"=== console connected: {addr[0]} ({'public' if peer_type == 1 else 'random'}) ===")
            # Small send buffer: a full one means old input reports waiting in line.
            conn.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4096)
            sess = Session(conn, (peer_le, peer_type), mgmt, mon, pad, local_le)
            sess.run()
            conn.close()
            STATS.streaming = False
            connected.clear()
            log("=== disconnected; advertising passively (press a button to reconnect) ===")
    except KeyboardInterrupt:
        pass
    finally:
        STATS.remove()
        mgmt.remove_advertising()
        log("advertisement removed; restarting bluetooth.service to restore the kernel's key list")
        subprocess.run(["systemctl", "restart", "bluetooth.service"])


if __name__ == "__main__":
    main()
