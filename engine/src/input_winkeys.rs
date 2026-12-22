//! macOS virtual key code to Windows virtual-key code. The protocol names keys by macOS code (docs/PROTOCOL.md),
//! so the Windows engine translates. US layout: the code is the physical key, as on the Mac.

/// The Windows virtual-key code, and whether the key is an "extended" one (arrows, Home/End, Delete: they need
/// `KEYEVENTF_EXTENDEDKEY` or the number pad's twins fire instead).
pub fn vk(code: u16) -> Option<(u16, bool)> {
    let plain = |vk| Some((vk, false));
    let extended = |vk| Some((vk, true));
    match code {
        0 => plain(0x41),
        1 => plain(0x53),
        2 => plain(0x44),
        3 => plain(0x46),
        4 => plain(0x48),
        5 => plain(0x47),
        6 => plain(0x5A),
        7 => plain(0x58),
        8 => plain(0x43),
        9 => plain(0x56),
        11 => plain(0x42),
        12 => plain(0x51),
        13 => plain(0x57),
        14 => plain(0x45),
        15 => plain(0x52),
        16 => plain(0x59),
        17 => plain(0x54),
        18 => plain(0x31),
        19 => plain(0x32),
        20 => plain(0x33),
        21 => plain(0x34),
        22 => plain(0x36),
        23 => plain(0x35),
        24 => plain(0xBB), // =
        25 => plain(0x39),
        26 => plain(0x37),
        27 => plain(0xBD), // -
        28 => plain(0x38),
        29 => plain(0x30),
        30 => plain(0xDD), // ]
        31 => plain(0x4F),
        32 => plain(0x55),
        33 => plain(0xDB), // [
        34 => plain(0x49),
        35 => plain(0x50),
        36 => plain(0x0D), // return
        37 => plain(0x4C),
        38 => plain(0x4A),
        39 => plain(0xDE), // '
        40 => plain(0x4B),
        41 => plain(0xBA), // ;
        42 => plain(0xDC), // \
        43 => plain(0xBC), // ,
        44 => plain(0xBF), // /
        45 => plain(0x4E),
        46 => plain(0x4D),
        47 => plain(0xBE), // .
        48 => plain(0x09), // tab
        49 => plain(0x20), // space
        50 => plain(0xC0), // `
        51 => plain(0x08), // backspace
        53 => plain(0x1B), // escape
        115 => extended(0x24), // home
        116 => extended(0x21), // page up
        117 => extended(0x2E), // forward delete
        119 => extended(0x23), // end
        121 => extended(0x22), // page down
        123 => extended(0x25), // left
        124 => extended(0x27), // right
        125 => extended(0x28), // down
        126 => extended(0x26), // up
        122 => plain(0x70),    // F1
        120 => plain(0x71),
        99 => plain(0x72),
        118 => plain(0x73),
        96 => plain(0x74),
        97 => plain(0x75),
        98 => plain(0x76),
        100 => plain(0x77),
        101 => plain(0x78),
        109 => plain(0x79),
        103 => plain(0x7A),
        111 => plain(0x7B), // F12
        105 => plain(0x7C),
        107 => plain(0x7D),
        113 => plain(0x7E),
        106 => plain(0x7F),
        64 => plain(0x80),
        79 => plain(0x81),
        80 => plain(0x82),
        90 => plain(0x83), // F20
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::vk;
    use crate::input::keycode;
    use std::collections::HashSet;

    #[test]
    fn every_key_name_the_protocol_accepts_has_a_windows_key() {
        let mut names: Vec<String> = ('a'..='z').chain('0'..='9').map(String::from).collect();
        names.extend(
            [
                "=", "-", "]", "[", "return", "'", ";", "\\", ",", "/", ".", "tab", "space", "`",
                "delete", "escape", "forwarddelete", "home", "end", "pageup", "pagedown", "left",
                "right", "down", "up",
            ]
            .map(String::from),
        );
        names.extend((1..=20).map(|n| format!("f{n}")));
        let mut seen = HashSet::new();
        for name in &names {
            let code = keycode(name).unwrap_or_else(|| panic!("no macOS code for {name}"));
            let (key, _) = vk(code).unwrap_or_else(|| panic!("no Windows key for {name}"));
            assert!(seen.insert(key), "{name}: virtual key {key:#x} used twice");
        }
    }

    #[test]
    fn letters_and_digits_are_their_ascii_codes() {
        for c in ('a'..='z').chain('0'..='9') {
            let (key, extended) = vk(keycode(&c.to_string()).unwrap()).unwrap();
            assert_eq!(key, c.to_ascii_uppercase() as u16, "{c}");
            assert!(!extended);
        }
    }

    #[test]
    fn navigation_keys_are_extended_and_unknown_codes_are_refused() {
        for name in ["left", "right", "up", "down", "home", "end", "forwarddelete"] {
            assert!(vk(keycode(name).unwrap()).unwrap().1, "{name}");
        }
        assert_eq!(vk(54), None);
        assert_eq!(vk(127), None);
    }
}
