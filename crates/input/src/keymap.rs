//! Key code tables: USB HID usage (page 0x07) <-> Linux evdev <-> Windows
//! scan code set 1.
//!
//! For keys whose evdev code is below 89, the evdev code *is* the set-1 scan
//! code (evdev numbering was derived from it). Extended keys carry an 0xE0
//! prefix on Windows; it is encoded here as `0xE000 | code`.

/// (HID usage, evdev code, Windows set-1 scan code or 0 if not mapped)
const TABLE: &[(u16, u16, u16)] = &[
    // letters
    (0x04, 30, 0x1E),
    (0x05, 48, 0x30),
    (0x06, 46, 0x2E),
    (0x07, 32, 0x20),
    (0x08, 18, 0x12),
    (0x09, 33, 0x21),
    (0x0A, 34, 0x22),
    (0x0B, 35, 0x23),
    (0x0C, 23, 0x17),
    (0x0D, 36, 0x24),
    (0x0E, 37, 0x25),
    (0x0F, 38, 0x26),
    (0x10, 50, 0x32),
    (0x11, 49, 0x31),
    (0x12, 24, 0x18),
    (0x13, 25, 0x19),
    (0x14, 16, 0x10),
    (0x15, 19, 0x13),
    (0x16, 31, 0x1F),
    (0x17, 20, 0x14),
    (0x18, 22, 0x16),
    (0x19, 47, 0x2F),
    (0x1A, 17, 0x11),
    (0x1B, 45, 0x2D),
    (0x1C, 21, 0x15),
    (0x1D, 44, 0x2C),
    // digits 1..0
    (0x1E, 2, 0x02),
    (0x1F, 3, 0x03),
    (0x20, 4, 0x04),
    (0x21, 5, 0x05),
    (0x22, 6, 0x06),
    (0x23, 7, 0x07),
    (0x24, 8, 0x08),
    (0x25, 9, 0x09),
    (0x26, 10, 0x0A),
    (0x27, 11, 0x0B),
    // control and punctuation
    (0x28, 28, 0x1C), // Enter
    (0x29, 1, 0x01),  // Escape
    (0x2A, 14, 0x0E), // Backspace
    (0x2B, 15, 0x0F), // Tab
    (0x2C, 57, 0x39), // Space
    (0x2D, 12, 0x0C), // - _
    (0x2E, 13, 0x0D), // = +
    (0x2F, 26, 0x1A), // [ {
    (0x30, 27, 0x1B), // ] }
    (0x31, 43, 0x2B), // \ |
    (0x33, 39, 0x27), // ; :
    (0x34, 40, 0x28), // ' "
    (0x35, 41, 0x29), // ` ~
    (0x36, 51, 0x33), // , <
    (0x37, 52, 0x34), // . >
    (0x38, 53, 0x35), // / ?
    (0x39, 58, 0x3A), // Caps Lock
    // F1..F12
    (0x3A, 59, 0x3B),
    (0x3B, 60, 0x3C),
    (0x3C, 61, 0x3D),
    (0x3D, 62, 0x3E),
    (0x3E, 63, 0x3F),
    (0x3F, 64, 0x40),
    (0x40, 65, 0x41),
    (0x41, 66, 0x42),
    (0x42, 67, 0x43),
    (0x43, 68, 0x44),
    (0x44, 87, 0x57),
    (0x45, 88, 0x58),
    // navigation block
    (0x46, 99, 0xE037),  // Print Screen
    (0x47, 70, 0x46),    // Scroll Lock
    (0x48, 119, 0),      // Pause (E1 sequence on Windows; not injected)
    (0x49, 110, 0xE052), // Insert
    (0x4A, 102, 0xE047), // Home
    (0x4B, 104, 0xE049), // Page Up
    (0x4C, 111, 0xE053), // Delete
    (0x4D, 107, 0xE04F), // End
    (0x4E, 109, 0xE051), // Page Down
    (0x4F, 106, 0xE04D), // Right
    (0x50, 105, 0xE04B), // Left
    (0x51, 108, 0xE050), // Down
    (0x52, 103, 0xE048), // Up
    // keypad
    (0x53, 69, 0x45),   // Num Lock
    (0x54, 98, 0xE035), // KP /
    (0x55, 55, 0x37),   // KP *
    (0x56, 74, 0x4A),   // KP -
    (0x57, 78, 0x4E),   // KP +
    (0x58, 96, 0xE01C), // KP Enter
    (0x59, 79, 0x4F),
    (0x5A, 80, 0x50),
    (0x5B, 81, 0x51),
    (0x5C, 75, 0x4B),
    (0x5D, 76, 0x4C),
    (0x5E, 77, 0x4D),
    (0x5F, 71, 0x47),
    (0x60, 72, 0x48),
    (0x61, 73, 0x49),
    (0x62, 82, 0x52),
    (0x63, 83, 0x53),    // KP .
    (0x64, 86, 0x56),    // non-US \ |
    (0x65, 127, 0xE05D), // Application / Menu
    // modifiers
    (0xE0, 29, 0x1D),    // Left Ctrl
    (0xE1, 42, 0x2A),    // Left Shift
    (0xE2, 56, 0x38),    // Left Alt
    (0xE3, 125, 0xE05B), // Left Meta / Windows
    (0xE4, 97, 0xE01D),  // Right Ctrl
    (0xE5, 54, 0x36),    // Right Shift
    (0xE6, 100, 0xE038), // Right Alt / AltGr
    (0xE7, 126, 0xE05C), // Right Meta
];

pub fn hid_from_evdev(code: u32) -> Option<u32> {
    TABLE
        .iter()
        .find(|e| u32::from(e.1) == code)
        .map(|e| u32::from(e.0))
}

pub fn evdev_from_hid(usage: u32) -> Option<u32> {
    TABLE
        .iter()
        .find(|e| u32::from(e.0) == usage)
        .map(|e| u32::from(e.1))
}

/// Windows set-1 scan code (`0xE0xx` for extended keys).
pub fn win_scan_from_hid(usage: u32) -> Option<u32> {
    TABLE
        .iter()
        .find(|e| u32::from(e.0) == usage && e.2 != 0)
        .map(|e| u32::from(e.2))
}

/// `scan` is the 8-bit code, `extended` the E0 flag.
pub fn hid_from_win_scan(scan: u32, extended: bool) -> Option<u32> {
    let full = if extended {
        0xE000 | (scan & 0xFF)
    } else {
        scan & 0xFF
    };
    TABLE
        .iter()
        .find(|e| e.2 != 0 && u32::from(e.2) == full)
        .map(|e| u32::from(e.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_no_duplicates() {
        for (i, a) in TABLE.iter().enumerate() {
            for b in &TABLE[i + 1..] {
                assert_ne!(a.0, b.0, "duplicate HID {:#x}", a.0);
                assert_ne!(a.1, b.1, "duplicate evdev {}", a.1);
                if a.2 != 0 {
                    assert_ne!(a.2, b.2, "duplicate scan {:#x}", a.2);
                }
            }
        }
    }

    #[test]
    fn round_trips() {
        for &(hid, ev, scan) in TABLE {
            let hid = u32::from(hid);
            assert_eq!(evdev_from_hid(hid), Some(u32::from(ev)));
            assert_eq!(hid_from_evdev(u32::from(ev)), Some(hid));
            if scan != 0 {
                let s = u32::from(scan);
                assert_eq!(win_scan_from_hid(hid), Some(s));
                assert_eq!(hid_from_win_scan(s & 0xFF, s & 0xE000 != 0), Some(hid));
            }
        }
    }

    #[test]
    fn basic_keys_match_known_values() {
        assert_eq!(hid_from_evdev(30), Some(0x04)); // KEY_A
        assert_eq!(win_scan_from_hid(0x04), Some(0x1E));
        assert_eq!(win_scan_from_hid(0x52), Some(0xE048)); // Up is extended
        assert_eq!(hid_from_win_scan(0x48, false), Some(0x60)); // KP8, not Up
        assert_eq!(hid_from_win_scan(0x48, true), Some(0x52)); // Up
        assert_eq!(win_scan_from_hid(0x48), None); // Pause not injectable
        // non-letter evdev codes below 89 equal set-1 scan codes
        for &(_, ev, scan) in TABLE {
            if ev < 89 {
                assert_eq!(u32::from(ev), u32::from(scan), "evdev {ev}");
            }
        }
    }
}
