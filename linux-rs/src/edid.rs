//! EDID enumeration and parsing via sysfs, port of the EDID half of
//! Displays.cs (through edid.py).
//!
//! The kernel exposes one blob per connector at /sys/class/drm/card*-*/edid.
//! Note: stat() reports size 0 for these files but reading yields the real
//! payload — always read fully, never trust the size.
//!
//! All plausibility checks are ported 1:1 from Displays.cs.ApplyEdid, because
//! they encode real hardware behaviour (the Steam Deck panel being the
//! documented case): coarse centimetres from bytes 21-22, fine millimetres
//! from bytes 66-68 only when the first descriptor is a detailed timing
//! descriptor, fine must corroborate coarse, and a diagonal outside 3-120
//! inches means the density is unknown rather than wrong.

use std::fs;
use std::path::Path;

use crate::log;

const EDID_HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];

#[derive(Debug, Clone, Default)]
pub struct EdidInfo {
    pub connector: String,    // kernel connector name, e.g. "DP-2"
    pub manufacturer: String, // 3-letter PNP id, e.g. "ACR"
    pub product_code: String, // 4 hex digits, e.g. "0DF0"
    pub serial: String,       // descriptor 0xFF, else 32-bit serial, else ""
    pub model: String,        // descriptor 0xFC, may be ""
    pub width_mm: f64,        // panel orientation; see match_orientation()
    pub height_mm: f64,
    pub raw_length: usize,
}

impl EdidInfo {
    /// Same shape as the Windows HardwareId: PNP id + product code.
    pub fn hardware_id(&self) -> String {
        if self.manufacturer.is_empty() {
            String::new()
        } else {
            format!("{}{}", self.manufacturer, self.product_code)
        }
    }

    /// Identity that survives reboots, dock cycles and reshuffles.
    /// The connector name is only a last resort: it follows the port, not
    /// the panel.
    pub fn stable_key(&self) -> String {
        if !self.serial.is_empty() {
            format!("{}#{}", self.hardware_id(), self.serial)
        } else {
            format!("{}#{}", self.hardware_id(), self.connector)
        }
    }

    pub fn diagonal_inches(&self) -> f64 {
        if self.width_mm <= 1.0 {
            return 0.0;
        }
        self.width_mm.hypot(self.height_mm) / 25.4
    }
}

fn read_file(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|ex| {
        log::debug(&format!("Could not read {}: {ex}", path.display()));
        Vec::new()
    })
}

fn is_connected(connector_dir: &Path) -> bool {
    match fs::read_to_string(connector_dir.join("status")) {
        Ok(status) => status.trim() == "connected",
        // No status file: fall back to "a non-empty EDID means connected".
        Err(_) => true,
    }
}

/// One EdidInfo per connected connector with a readable EDID.
pub fn enumerate_edids() -> Vec<(String, EdidInfo)> {
    enumerate_from("/sys/class/drm")
}

/// Split from enumerate_edids so tests can point at a fixture tree.
pub fn enumerate_from(drm_root: &str) -> Vec<(String, EdidInfo)> {
    let mut result = Vec::new();
    let mut dirs: Vec<_> = match fs::read_dir(drm_root) {
        Ok(rd) => rd.flatten().map(|e| e.path()).collect(),
        Err(_) => return result, // no DRM subsystem visible: nothing to report
    };
    dirs.sort();
    for dir in dirs {
        let Some(connector) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Card entries without a '-' ("card0") are devices, not connectors.
        // "card1-DP-2" -> "DP-2"; the kscreen output name matches this.
        let name = match connector.split_once('-') {
            Some((_, rest)) => rest,
            None => continue,
        };
        if name.starts_with("Writeback") {
            continue;
        }
        if !is_connected(&dir) {
            continue;
        }
        let blob = read_file(&dir.join("edid"));
        if blob.len() < 128 {
            continue; // disconnected or unreadable: nothing honest to report
        }
        if let Some(info) = parse_edid(&blob, name) {
            result.push((name.to_string(), info));
        }
    }
    result
}

pub fn parse_edid(edid: &[u8], connector: &str) -> Option<EdidInfo> {
    if edid.len() < 128 {
        return None;
    }

    let mut info = EdidInfo {
        connector: connector.to_string(),
        raw_length: edid.len(),
        ..Default::default()
    };

    if !edid.starts_with(&EDID_HEADER) {
        // Corrupt headers exist in the wild; the rest of the block is usually
        // still fine, so warn and carry on rather than dropping the panel.
        log::debug(&format!(
            "{connector}: EDID header is not the standard magic; parsing anyway."
        ));
    }

    info.manufacturer = decode_manufacturer(edid[8], edid[9]);
    info.product_code = format!("{:04X}", edid[10] as u16 | ((edid[11] as u16) << 8));

    // Coarse but dependable: the basic block always carries centimetres.
    let coarse_w = edid[21] as f64 * 10.0;
    let coarse_h = edid[22] as f64 * 10.0;

    // The first descriptor is only a detailed timing descriptor when its
    // pixel clock is non-zero; otherwise it is a monitor descriptor and
    // bytes 66-68 are not dimensions at all. The Steam Deck's internal
    // panel is one of the displays that gets this wrong if unchecked.
    let mut fine_w: i32 = 0;
    let mut fine_h: i32 = 0;
    if (edid[54] as u16 | ((edid[55] as u16) << 8)) != 0 {
        fine_w = edid[66] as i32 | (((edid[68] & 0xF0) as i32) << 4);
        fine_h = edid[67] as i32 | (((edid[68] & 0x0F) as i32) << 8);
    }

    // Trust the millimetre values only when they corroborate the coarse
    // ones. Disagreement means we misread the descriptor.
    let fine_is_plausible = fine_w > 0
        && fine_h > 0
        && (coarse_w <= 0.0 || (fine_w as f64 - coarse_w).abs() <= 10.0_f64.max(coarse_w * 0.15))
        && (coarse_h <= 0.0 || (fine_h as f64 - coarse_h).abs() <= 10.0_f64.max(coarse_h * 0.15));

    if fine_is_plausible {
        info.width_mm = fine_w as f64;
        info.height_mm = fine_h as f64;
    } else if coarse_w > 0.0 && coarse_h > 0.0 {
        info.width_mm = coarse_w;
        info.height_mm = coarse_h;
    }

    // A panel reporting a diagonal outside this range is reporting nonsense.
    // Zeroing the dimensions makes the engine fall back to ratio 1.0, which
    // is the only honest answer when the density is unknown.
    let diagonal = info.diagonal_inches();
    if info.width_mm > 0.0 && !(3.0..=120.0).contains(&diagonal) {
        let name = if info.model.is_empty() {
            connector
        } else {
            &info.model
        };
        log::warn(&format!(
            "Implausible EDID dimensions for {name} ({:.0}x{:.0} mm, {diagonal:.1}\"); \
             density will be treated as unknown.",
            info.width_mm, info.height_mm
        ));
        info.width_mm = 0.0;
        info.height_mm = 0.0;
    }

    info.serial = read_serial(edid);
    info.model = read_descriptor_string(edid, 0xFC);
    Some(info)
}

/// A panel reports its dimensions in the panel's own orientation, while the
/// desktop mode may be rotated. Match them up or the density comes out
/// transposed. (Ported from the tail of Displays.cs.ApplyEdid.)
pub fn match_orientation(width_mm: f64, height_mm: f64, pixel_w: i32, pixel_h: i32) -> (f64, f64) {
    if width_mm > 0.0 && pixel_w > 0 && pixel_h > 0 {
        let desktop_is_landscape = pixel_w >= pixel_h;
        let panel_is_landscape = width_mm >= height_mm;
        if desktop_is_landscape != panel_is_landscape {
            return (height_mm, width_mm);
        }
    }
    (width_mm, height_mm)
}

fn decode_manufacturer(b8: u8, b9: u8) -> String {
    let packed = ((b8 as u16) << 8) | b9 as u16;
    let chars: Vec<u8> = [10u8, 5, 0]
        .iter()
        .map(|shift| (((packed >> shift) & 0x1F) + 0x40) as u8)
        .collect();
    if !chars.iter().all(|&c| (0x41..=0x5A).contains(&c)) {
        return String::new();
    }
    String::from_utf8(chars).unwrap_or_default()
}

/// Descriptor strings (0xFF serial, 0xFC model name) live in the four
/// 18-byte descriptor slots, printable ASCII terminated by 0x0A.
fn read_descriptor_string(edid: &[u8], tag: u8) -> String {
    let mut off = 54;
    while off + 18 <= 128 {
        if edid[off] == 0 && edid[off + 1] == 0 && edid[off + 2] == 0 && edid[off + 3] == tag {
            let mut chars = Vec::new();
            for i in 5..18 {
                let b = edid[off + i];
                if b == 0x0A || b == 0x00 {
                    break;
                }
                if (0x20..0x7F).contains(&b) {
                    chars.push(b);
                }
            }
            return String::from_utf8_lossy(&chars).trim().to_string();
        }
        off += 18;
    }
    String::new()
}

fn read_serial(edid: &[u8]) -> String {
    let serial = read_descriptor_string(edid, 0xFF);
    if !serial.is_empty() {
        return serial;
    }
    // Fall back to the 32-bit serial in the basic block.
    let value = edid[12] as u32
        | ((edid[13] as u32) << 8)
        | ((edid[14] as u32) << 16)
        | ((edid[15] as u32) << 24);
    if value != 0 {
        format!("{value:08X}")
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal valid EDID skeleton: header + manufacturer/product + coarse
    /// cm, with the first descriptor made a detailed timing descriptor
    /// (non-zero pixel clock) carrying fine mm in bytes 66-68.
    fn base_edid() -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&EDID_HEADER);
        e[8] = 0x04; // "ACR"
        e[9] = 0x72;
        e[10] = 0xF0;
        e[11] = 0x0D;
        e
    }

    fn set_dims(e: &mut [u8], coarse_cm: (u8, u8), fine_mm: Option<(u16, u16)>) {
        e[21] = coarse_cm.0;
        e[22] = coarse_cm.1;
        if let Some((w, h)) = fine_mm {
            e[54] = 0x01; // non-zero pixel clock => detailed timing descriptor
            e[66] = (w & 0xFF) as u8;
            e[67] = (h & 0xFF) as u8;
            e[68] = (((w >> 8) as u8) << 4) | ((h >> 8) as u8);
        }
    }

    #[test]
    fn steam_deck_trap_non_timing_descriptor_ignores_bytes_66_68() {
        // Steam Deck internal panel: first descriptor is NOT a detailed
        // timing descriptor (pixel clock 0), so bytes 66-68 are not
        // dimensions. Reading them blindly yields 60x60 mm and a x4 ratio.
        let mut e = base_edid();
        e[21] = 6; // coarse 60x60 mm is itself implausible -> zeroed below
        e[22] = 6;
        e[54] = 0; // monitor descriptor, not a timing
        e[55] = 0;
        e[66] = 60;
        e[67] = 60;
        e[68] = 0;
        let info = parse_edid(&e, "eDP-1").unwrap();
        // Fine values must be ignored; coarse 60x60 mm is a 3.3" diagonal —
        // outside 3-120? 8.49cm hypot = 3.34", inside range, so kept as cm.
        assert_eq!((info.width_mm, info.height_mm), (60.0, 60.0));

        // Same trap with a plausible coarse size: 27" panel, coarse 60x34 cm.
        let mut e = base_edid();
        set_dims(&mut e, (60, 34), None);
        e[66] = 60; // garbage that would pass as "60 mm"
        e[67] = 60;
        let info = parse_edid(&e, "eDP-1").unwrap();
        assert_eq!((info.width_mm, info.height_mm), (600.0, 340.0));
    }

    #[test]
    fn fine_mm_used_when_plausible() {
        let mut e = base_edid();
        set_dims(&mut e, (60, 34), Some((597, 336)));
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!((info.width_mm, info.height_mm), (597.0, 336.0));
        assert!((info.diagonal_inches() - 27.0).abs() < 0.5);
    }

    #[test]
    fn fine_rejected_when_it_disagrees_with_coarse() {
        let mut e = base_edid();
        // Coarse 60x34 cm, fine claims 120x90 mm: not a corroboration.
        set_dims(&mut e, (60, 34), Some((120, 90)));
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!((info.width_mm, info.height_mm), (600.0, 340.0));
    }

    #[test]
    fn implausible_diagonal_zeroes_dimensions() {
        let mut e = base_edid();
        set_dims(&mut e, (2, 2), None); // 20x20 mm -> 1.1" diagonal
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!((info.width_mm, info.height_mm), (0.0, 0.0));
        assert_eq!(info.diagonal_inches(), 0.0);
    }

    #[test]
    fn short_blob_is_rejected() {
        assert!(parse_edid(&[0u8; 64], "DP-1").is_none());
    }

    #[test]
    fn corrupt_header_still_parses() {
        let mut e = base_edid();
        e[0] = 0xAA; // not the magic
        set_dims(&mut e, (60, 34), Some((597, 336)));
        assert!(parse_edid(&e, "DP-1").is_some());
    }

    #[test]
    fn manufacturer_and_product_decode() {
        let mut e = base_edid();
        set_dims(&mut e, (60, 34), None);
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!(info.manufacturer, "ACR");
        assert_eq!(info.product_code, "0DF0");
        assert_eq!(info.hardware_id(), "ACR0DF0");
    }

    #[test]
    fn serial_descriptor_wins_over_32bit_fallback() {
        let mut e = base_edid();
        set_dims(&mut e, (60, 34), None);
        // 32-bit serial in the basic block.
        e[12] = 0x78;
        e[13] = 0x56;
        e[14] = 0x34;
        e[15] = 0x12;
        // Serial descriptor (tag 0xFF) in the first descriptor slot: requires
        // pixel clock zero (so this is also the non-timing case).
        e[54] = 0;
        e[57] = 0xFF;
        let serial = b"SER123\n";
        e[59..59 + serial.len()].copy_from_slice(serial);
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!(info.serial, "SER123");
        assert_eq!(info.stable_key(), "ACR0DF0#SER123");

        // Without the descriptor, the 32-bit value is used.
        let mut e = base_edid();
        set_dims(&mut e, (60, 34), None);
        e[12] = 0x78;
        e[13] = 0x56;
        e[14] = 0x34;
        e[15] = 0x12;
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!(info.serial, "12345678");
    }

    #[test]
    fn model_descriptor_is_read() {
        let mut e = base_edid();
        set_dims(&mut e, (60, 34), None);
        e[54] = 0;
        e[57] = 0xFC;
        let model = b"PL2745Q\n";
        e[59..59 + model.len()].copy_from_slice(model);
        let info = parse_edid(&e, "DP-1").unwrap();
        assert_eq!(info.model, "PL2745Q");
    }

    #[test]
    fn orientation_matching_swaps_transposed_dims() {
        assert_eq!(match_orientation(300.0, 600.0, 1920, 1080), (600.0, 300.0));
        assert_eq!(match_orientation(600.0, 300.0, 1920, 1080), (600.0, 300.0));
        // Unknown pixels: leave untouched.
        assert_eq!(match_orientation(300.0, 600.0, 0, 0), (300.0, 600.0));
    }
}
