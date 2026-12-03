//! Switch 2 Pro Controller facts: the pairing handshake crypto, the GATT
//! database with the real controller's handle layout, and the flash blocks
//! and replies the console reads during bring-up.
//!
//! From ndeadly/switch2_controller_research and the espp switch2_pro component
//! (MIT), which credits zhantss/ESP32-BLE5-NSController-Emulator (MIT).

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};

pub const B1: [u8; 16] = [
    0x5c, 0xf6, 0xee, 0x79, 0x2c, 0xdf, 0x05, 0xe1, 0xba, 0x2b, 0x63, 0x25, 0xc4, 0x1a, 0x5f, 0x10,
];

/// LTK = A1 xor B1.
pub fn derive_ltk(a1: &[u8]) -> [u8; 16] {
    let mut k = [0u8; 16];
    for i in 0..16 {
        k[i] = a1[i] ^ B1[i];
    }
    k
}

/// B2 = AES-128-ECB(reversed LTK, reversed A2).
pub fn confirm(ltk: &[u8; 16], a2: &[u8]) -> [u8; 16] {
    let mut key = *ltk;
    key.reverse();
    let mut blk = [0u8; 16];
    for i in 0..16 {
        blk[i] = a2[15 - i];
    }
    let c = Aes128::new(GenericArray::from_slice(&key));
    let mut b = GenericArray::clone_from_slice(&blk);
    c.encrypt_block(&mut b);
    b.into()
}

pub fn self_test() -> bool {
    let a1 = unhex("3503e92982877124bea80c664615834b");
    let a2 = unhex("6fc6df8ad8fedf15bb8c15e91f320544");
    let ltk = derive_ltk(&a1);
    ltk.to_vec() == unhex("69f50750ae5874c504836f43820fdc5b") && confirm(&ltk, &a2).to_vec() == unhex("134c97f511b9b6dd4d86fd40f536e9ed")
}

pub fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap_or(0)).collect()
}

// ---------------------------------------------------------------- GATT

pub const R: u8 = 0x02;
pub const WNR: u8 = 0x04;
pub const W: u8 = 0x08;
pub const N: u8 = 0x10;

pub const INPUT_H: u16 = 0x000E;
pub const CMD_H: u16 = 0x0014;
pub const VIBCMD_H: u16 = 0x0016;
pub const RSP1_H: u16 = 0x001A;
pub const RSP2_H: u16 = 0x001E;

pub const DEVICE_NAME: &[u8] = b"Pro Controller";

/// A 16-bit or 128-bit UUID in ATT (little-endian) byte order.
fn uuid(s: &str) -> Vec<u8> {
    if s.len() == 4 {
        return u16::from_str_radix(s, 16).unwrap().to_le_bytes().to_vec();
    }
    let mut b = unhex(&s.replace('-', ""));
    b.reverse();
    b
}

pub fn u16_uuid(v: u16) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

pub struct Attr {
    pub h: u16,
    pub typ: Vec<u8>,
    pub value: Vec<u8>,
    /// Service group end handle (services only).
    pub end: Option<u16>,
}

const REPORT_RATE: &str = "679d5510-5a24-4dee-9557-95df80486ecb";
const RSP_DESC: &str = "b746df8c-f358-495b-9cd2-e3bbeda4f979";

/// The real Pro Controller 2 layout, handles 0x0001..0x0038.
pub fn build_db() -> Vec<Attr> {
    type Ch = (&'static str, u8, &'static [&'static str]);
    let services: [(&str, &[Ch]); 4] = [
        (
            "00c5af5d-1964-4e30-8f51-1956f96bd280",
            &[
                ("00c5af5d-1964-4e30-8f51-1956f96bd281", R, &[]),
                ("00c5af5d-1964-4e30-8f51-1956f96bd282", W, &[]),
                ("00c5af5d-1964-4e30-8f51-1956f96bd283", R, &[]),
            ],
        ),
        (
            "ab7de9be-89fe-49ad-828f-118f09df7fd0",
            &[
                ("ab7de9be-89fe-49ad-828f-118f09df7fd2", R | N, &[REPORT_RATE]), // 0x000a common input
                ("7492866c-ec3e-4619-8258-32755ffcc0f8", R | N, &[REPORT_RATE]), // 0x000e Pro 2 input
                ("cc483f51-9258-427d-a939-630c31f72b05", WNR, &[]),              // 0x0012 vibration
                ("649d4ac9-8eb7-4e6c-af44-1ea54fe5f005", WNR, &[]),              // 0x0014 command
                ("3dacbc7e-6955-40b5-8eaf-6f9809e8b379", WNR, &[]),              // 0x0016 vibration+command
                ("4147423d-fdae-4df7-a4f7-d23e5df59f8d", WNR, &[]),              // 0x0018 firmware update
                ("c765a961-d9d8-4d36-a20a-5315b111836a", N, &[RSP_DESC]),        // 0x001a response 1
                ("506d9f7d-4278-4e95-a549-326ba77657e0", N, &[RSP_DESC]),        // 0x001e response 2
                ("d3bd69d2-841c-4241-ab15-f86f406d2a80", N, &[RSP_DESC]),        // 0x0022
                ("ab7de9be-89fe-49ad-828f-118f09df7fde", R | N, &[REPORT_RATE]), // 0x0026
                ("ab7de9be-89fe-49ad-828f-118f09df7fdf", WNR, &[]),              // 0x002a
                ("cc483f51-9258-427d-a939-630c31f72b06", WNR, &[]),              // 0x002c headset audio out
                ("7492866c-ec3e-4619-8258-32755ffcc0f9", R | N, &[REPORT_RATE]), // 0x002e headset audio in
                ("3dacbc7e-6955-40b5-8eaf-6f9809e8b380", WNR, &[]),              // 0x0032
            ],
        ),
        ("1800", &[("2a00", R, &[]), ("2a01", R, &[])]),
        ("1801", &[]),
    ];
    let mut attrs = Vec::new();
    let mut h: u16 = 1;
    for (suuid, chars) in services {
        let svc_idx = attrs.len();
        attrs.push(Attr { h, typ: u16_uuid(0x2800), value: uuid(suuid), end: Some(0) });
        h += 1;
        for (cuuid, props, descs) in chars {
            let vh = h + 1;
            let mut decl = vec![*props];
            decl.extend_from_slice(&vh.to_le_bytes());
            decl.extend_from_slice(&uuid(cuuid));
            attrs.push(Attr { h, typ: u16_uuid(0x2803), value: decl, end: None });
            let val = match *cuuid {
                "2a00" => DEVICE_NAME.to_vec(),
                "2a01" => 0x03C4u16.to_le_bytes().to_vec(),
                _ => Vec::new(),
            };
            attrs.push(Attr { h: vh, typ: uuid(cuuid), value: val, end: None });
            h = vh + 1;
            if props & N != 0 {
                attrs.push(Attr { h, typ: u16_uuid(0x2902), value: vec![0, 0], end: None });
                h += 1;
            }
            for d in descs.iter() {
                attrs.push(Attr { h, typ: uuid(d), value: Vec::new(), end: None });
                h += 1;
            }
        }
        attrs[svc_idx].end = Some(h - 1);
    }
    // Service-1 values the console reads by type first on every connection;
    // with the real values it skips discovery (a console that already knows
    // the controller rejects the discovery fallback). From ndeadly's captures.
    for a in attrs.iter_mut() {
        match a.h {
            0x0003 => a.value = unhex("04000500010100"),
            0x0007 => a.value = unhex("443dd015f89e932e"),
            _ => {}
        }
    }
    debug_assert_eq!(attrs.last().map(|a| a.h), Some(0x0038));
    debug_assert!(attrs.iter().any(|a| a.h == INPUT_H && a.typ == uuid("7492866c-ec3e-4619-8258-32755ffcc0f8")));
    attrs
}

/// A real controller reports the declaration handle for these two in its Read
/// By Type reply.
pub fn read_by_type_handle(h: u16) -> u16 {
    match h {
        0x0003 => 0x0002,
        0x0007 => 0x0006,
        _ => h,
    }
}

// ---------------------------------------------------------------- flash

/// Flash blocks the console reads during bring-up (from a real Pro Controller 2).
/// The controller's serial (flash 0x13002): a genuine Pro Controller 2's
/// form, "HE" (Pro Controller 2) + plant "W7" + "000" + a 7-digit unit
/// number, here made from the PC's Bluetooth address so it stays the same on
/// this PC and is nobody else's. The console doesn't check it (as found by
/// PicoSwitch2, docs/switch2/serial-generation.md); research notes commonly
/// use a real third party's serial instead.
pub fn serial(own: &[u8; 6]) -> String {
    // FNV-1a
    let h = own.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
    format!("HEW7000{:07}", h % 10_000_000)
}

/// Flash blocks the console reads during bring-up. Apart from the serial,
/// as published from a real Pro Controller 2 (identity, stick calibration).
pub fn flash_blocks(own: &[u8; 6]) -> Vec<(u32, Vec<u8>)> {
    let mut f013000 = unhex("0100");
    f013000.extend(serial(own).as_bytes());
    f013000.extend(unhex("0000 7e056920010601232323a0a0a0e6e6e6323232"));
    f013000.resize(64, 0xFF);
    let mut f013080 = unhex("01add99a555665a0000aa0000ae2200ee2200e9aadd99aadd90aa5500aa5502ff6622ff6620affffb367832e665e3a065f");
    f013080.resize(64, 0xFF);
    let mut f0130c0 = unhex("01add99a555665a0000aa0000ae2200ee2200e9aadd99aadd90aa5500aa5502ff6622ff6620affff2c0884d165632a2662");
    f0130c0.resize(64, 0xFF);
    let mut f013100 = vec![0u8; 12];
    f013100.extend(unhex("a6f262bda800083d2fed2041"));
    vec![
        (0x013000, f013000),
        (0x013040, unhex("3be0d341c6606abc4dd7a2bb711edd37")),
        (0x013080, f013080),
        (0x0130C0, f0130c0),
        (0x013100, f013100),
    ]
}

pub fn flash_read(blocks: &[(u32, Vec<u8>)], addr: u32, n: usize) -> Vec<u8> {
    (0..n as u32)
        .map(|i| {
            let a = addr + i;
            blocks
                .iter()
                .find(|(base, b)| a >= *base && a < base + b.len() as u32)
                .map(|(base, b)| b[(a - base) as usize])
                .unwrap_or(0xFF)
        })
        .collect()
}

/// Reply to command 0x11/0x03 (late init), as a real Pro Controller 2.
pub const BLOB_11_03: [u8; 29] = [
    0x01, 0x20, 0x03, 0x00, 0x00, 0x0a, 0xe8, 0x1c, 0x3b, 0x79, 0x7d, 0x8b, 0x3a, 0x0a, 0xe8, 0x9c, 0x42, 0x58, 0xa0, 0x0b,
    0x42, 0x0a, 0xe8, 0x9c, 0x41, 0x58, 0xa0, 0x0b, 0x41,
];

/// 9-byte stick calibration -> (cx, cy, x+, y+, x-, y-), 12-bit values.
pub fn decode_cal(b: &[u8]) -> [f32; 6] {
    let mut v = [0f32; 6];
    for i in 0..3 {
        let (b0, b1, b2) = (b[3 * i] as u32, b[3 * i + 1] as u32, b[3 * i + 2] as u32);
        v[2 * i] = (b0 | (b1 & 0x0F) << 8) as f32;
        v[2 * i + 1] = (b1 >> 4 | b2 << 4) as f32;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto() {
        assert!(self_test());
    }

    #[test]
    fn db_layout() {
        let db = build_db();
        let h = |x: u16| db.iter().find(|a| a.h == x).unwrap();
        assert_eq!(h(0x000E).typ, uuid("7492866c-ec3e-4619-8258-32755ffcc0f8"));
        assert_eq!(h(0x0016).typ, uuid("3dacbc7e-6955-40b5-8eaf-6f9809e8b379"));
        assert_eq!(h(0x001E).typ, uuid("506d9f7d-4278-4e95-a549-326ba77657e0"));
        assert_eq!(h(0x0032).typ, uuid("3dacbc7e-6955-40b5-8eaf-6f9809e8b380"));
        assert_eq!(h(0x0033).value, u16_uuid(0x1800));
        assert_eq!(db.last().unwrap().h, 0x0038);
    }

    #[test]
    fn flash() {
        let f = flash_blocks(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(&flash_read(&f, 0x013000, 4), &[0x01, 0x00, 0x48, 0x45]);
        let s = serial(&[1, 2, 3, 4, 5, 6]);
        assert!(s.len() == 14 && s.starts_with("HEW7000") && s != serial(&[1, 2, 3, 4, 5, 7]), "{s}");
        assert_eq!(&f[0].1[2..16], s.as_bytes());
        assert_eq!(f[0].1.len(), 64);
        assert_eq!(f[0].1[16..22], [0x00, 0x00, 0x7e, 0x05, 0x69, 0x20]);
        assert_eq!(decode_cal(&f[2].1[0x28..0x31]), [1971.0, 2102.0, 1582.0, 1510.0, 1594.0, 1520.0]);
        assert_eq!(decode_cal(&f[3].1[0x28..0x31]), [2092.0, 2112.0, 1489.0, 1590.0, 1578.0, 1570.0]);
    }
}
