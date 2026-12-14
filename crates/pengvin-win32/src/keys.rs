pub fn virtual_key_evdev(evdev: u32) -> Option<u8> {
    let evdev = u8::try_from(evdev).ok()?;
    Some(match evdev {
        1 => 0x1B,                    // Esc
        2..=10 => b'1' + (evdev - 2), // 1-9
        11 => b'0',
        12 => 0xBD, // -
        13 => 0xBB, // =
        14 => 0x08, // Backspace
        15 => 0x09, // Tab
        16 => b'Q',
        17 => b'W',
        18 => b'E',
        19 => b'R',
        20 => b'T',
        21 => b'Y',
        22 => b'U',
        23 => b'I',
        24 => b'O',
        25 => b'P',
        26 => 0xDB, // [
        27 => 0xDD, // ]
        28 => 0x0D, // Enter
        29 => 0xA2, // Left Ctrl
        30 => b'A',
        31 => b'S',
        32 => b'D',
        33 => b'F',
        34 => b'G',
        35 => b'H',
        36 => b'J',
        37 => b'K',
        38 => b'L',
        39 => 0xBA, // ;
        40 => 0xDE, // '
        41 => 0xC0, // `
        42 => 0xA0, // Left Shift
        43 => 0xDC, // \
        44 => b'Z',
        45 => b'X',
        46 => b'C',
        47 => b'V',
        48 => b'B',
        49 => b'N',
        50 => b'M',
        51 => 0xBC,                     // ,
        52 => 0xBE,                     // .
        53 => 0xBF,                     // /
        54 => 0xA1,                     // Right Shift
        55 => 0x6A,                     // Num *
        56 => 0xA4,                     // Left Alt
        57 => 0x20,                     // Space
        58 => 0x14,                     // Caps Lock
        59..=68 => 0x70 + (evdev - 59), // F1-F10
        69 => 0x90,                     // Num Lock
        70 => 0x91,                     // Scroll Lock
        71 => 0x67,                     // Num 7
        72 => 0x68,                     // Num 8
        73 => 0x69,                     // Num 9
        74 => 0x6D,                     // Num -
        75 => 0x64,                     // Num 4
        76 => 0x65,                     // Num 5
        77 => 0x66,                     // Num 6
        78 => 0x6B,                     // Num +
        79 => 0x61,                     // Num 1
        80 => 0x62,                     // Num 2
        81 => 0x63,                     // Num 3
        82 => 0x60,                     // Num 0
        83 => 0x6E,                     // Num .
        86 => 0xE2,                     // the key left of Z on ISO boards
        87 => 0x7A,                     // F11
        88 => 0x7B,                     // F12
        96 => 0x0D,                     // Num Enter
        97 => 0xA3,                     // Right Ctrl
        98 => 0x6F,                     // Num /
        99 => 0x2C,                     // Print Screen
        100 => 0xA5,                    // Right Alt
        102 => 0x24,                    // Home
        103 => 0x26,                    // Up
        104 => 0x21,                    // Page Up
        105 => 0x25,                    // Left
        106 => 0x27,                    // Right
        107 => 0x23,                    // End
        108 => 0x28,                    // Down
        109 => 0x22,                    // Page Down
        110 => 0x2D,                    // Insert
        111 => 0x2E,                    // Delete
        119 => 0x13,                    // Pause
        125 => 0x5B,                    // Left Windows
        126 => 0x5C,                    // Right Windows
        127 => 0x5D,                    // Menu
        _ => return None,
    })
}

pub fn virtual_key(code: u8) -> Option<u8> {
    virtual_key_evdev(u32::from(code.checked_sub(8)?))
}

/// The scan code of virtual key `vk` (0xE0xx for extended keys), as the
/// Windows host reports it: `MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX)`, with
/// the 0xE0 prefix on the navigation keys (`gameinput`'s host adds it there).
/// 0 for a key without one.
pub fn scan_code(vk: u8) -> u32 {
    match vk {
        0x1B => 0x01,
        b'1'..=b'9' => 0x02 + u32::from(vk - b'1'),
        b'0' => 0x0B,
        0xBD => 0x0C,
        0xBB => 0x0D,
        0x08 => 0x0E,
        0x09 => 0x0F,
        b'Q' => 0x10,
        b'W' => 0x11,
        b'E' => 0x12,
        b'R' => 0x13,
        b'T' => 0x14,
        b'Y' => 0x15,
        b'U' => 0x16,
        b'I' => 0x17,
        b'O' => 0x18,
        b'P' => 0x19,
        0xDB => 0x1A,
        0xDD => 0x1B,
        0x0D => 0x1C,
        0xA2 => 0x1D,
        b'A' => 0x1E,
        b'S' => 0x1F,
        b'D' => 0x20,
        b'F' => 0x21,
        b'G' => 0x22,
        b'H' => 0x23,
        b'J' => 0x24,
        b'K' => 0x25,
        b'L' => 0x26,
        0xBA => 0x27,
        0xDE => 0x28,
        0xC0 => 0x29,
        0xA0 => 0x2A,
        0xDC => 0x2B,
        b'Z' => 0x2C,
        b'X' => 0x2D,
        b'C' => 0x2E,
        b'V' => 0x2F,
        b'B' => 0x30,
        b'N' => 0x31,
        b'M' => 0x32,
        0xBC => 0x33,
        0xBE => 0x34,
        0xBF => 0x35,
        0xA1 => 0x36,
        0x6A => 0x37,
        0xA4 => 0x38,
        0x20 => 0x39,
        0x14 => 0x3A,
        0x70..=0x79 => 0x3B + u32::from(vk - 0x70),
        0x90 => 0x45,
        0x91 => 0x46,
        0x67 => 0x47,
        0x68 => 0x48,
        0x69 => 0x49,
        0x6D => 0x4A,
        0x64 => 0x4B,
        0x65 => 0x4C,
        0x66 => 0x4D,
        0x6B => 0x4E,
        0x61 => 0x4F,
        0x62 => 0x50,
        0x63 => 0x51,
        0x60 => 0x52,
        0x6E => 0x53,
        0xE2 => 0x56,
        0x7A => 0x57,
        0x7B => 0x58,
        0xA3 => 0xE01D,
        0x6F => 0xE035,
        0x2C => 0xE037,
        0xA5 => 0xE038,
        0x13 => 0xE11D,
        0x24 => 0xE047,
        0x26 => 0xE048,
        0x21 => 0xE049,
        0x25 => 0xE04B,
        0x27 => 0xE04D,
        0x23 => 0xE04F,
        0x28 => 0xE050,
        0x22 => 0xE051,
        0x2D => 0xE052,
        0x2E => 0xE053,
        0x5B => 0xE05B,
        0x5C => 0xE05C,
        0x5D => 0xE05D,
        _ => 0,
    }
}

pub fn held(keymap: &[u8; 32]) -> Vec<u8> {
    let mut down: Vec<u8> = (0..=255u8)
        .filter(|&code| keymap[usize::from(code / 8)] & (1 << (code % 8)) != 0)
        .filter_map(virtual_key)
        .collect();
    down.sort_unstable();
    down.dedup();
    down
}

pub fn held_evdev(evdev_codes: impl IntoIterator<Item = u32>) -> Vec<u8> {
    let mut down: Vec<u8> = evdev_codes
        .into_iter()
        .filter_map(virtual_key_evdev)
        .collect();
    down.sort_unstable();
    down.dedup();
    down
}
