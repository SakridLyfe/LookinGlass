//! Switch the sc0710 driver between "convert HDR to SDR" (the card's
//! hardware tonemap, good for OBS/recording) and "pass HDR10 through" (for
//! LookinGlass's HDR output). These are module parameters in /sys, root-only
//! by default; packaging/99-lookinglass-hdr.rules lets the `wheel` group
//! write them. Whatever was set when LookinGlass started is restored on exit.

const HW: &str = "/sys/module/sc0710/parameters/hw_tonemap";
const SW: &str = "/sys/module/sc0710/parameters/sw_tonemap";

pub struct DriverHdr {
    original: Option<(String, String)>,
    pub passthrough: bool,
}

fn read(p: &str) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

impl DriverHdr {
    pub fn new() -> Self {
        let original = read(HW).zip(read(SW));
        let passthrough = original.as_ref().is_some_and(|(hw, sw)| hw == "0" && sw == "0");
        DriverHdr { original, passthrough }
    }

    /// The driver is present and LookinGlass may change its HDR mode.
    pub fn writable(&self) -> bool {
        self.original.is_some()
            && [HW, SW].iter().all(|p| std::fs::OpenOptions::new().write(true).open(p).is_ok())
    }

    /// true: pass HDR10 through untouched; false: restore the original mode.
    pub fn set_passthrough(&mut self, on: bool) -> Result<(), String> {
        let Some((hw0, sw0)) = self.original.clone() else { return Err("sc0710 driver not loaded".into()) };
        let (hw, sw) = if on { ("0".to_string(), "0".to_string()) } else { (hw0, sw0) };
        if read(HW).as_deref() == Some(hw.as_str()) && read(SW).as_deref() == Some(sw.as_str()) {
            self.passthrough = on;
            return Ok(());
        }
        // hw first when turning it off, so the CPU tonemap never kicks in between.
        std::fs::write(HW, &hw).map_err(|e| format!("{HW}: {e}"))?;
        std::fs::write(SW, &sw).map_err(|e| format!("{SW}: {e}"))?;
        log::info!("card HDR mode: {}", if on { "HDR10 passthrough" } else { "restored (hw_tonemap/sw_tonemap as before)" });
        self.passthrough = on;
        Ok(())
    }

    pub fn restore(&mut self) {
        if self.passthrough && self.original.as_ref().is_some_and(|(hw, sw)| !(hw == "0" && sw == "0")) {
            let _ = self.set_passthrough(false);
        }
    }
}
