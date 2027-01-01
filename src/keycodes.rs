//! What a QMK key code does, in words, and the lists the key picker offers.
//! Numbers from `quantum/keycodes.h` in Keychron's firmware.

/// (code, short text for a keycap, what it does)
pub type Entry = (u16, &'static str, &'static str);

pub const NONE: u16 = 0;
/// Does what the layer below says.
pub const PASS: u16 = 1;

pub const LETTERS: &[Entry] = &[
    (0x04, "A", "A"), (0x05, "B", "B"), (0x06, "C", "C"), (0x07, "D", "D"), (0x08, "E", "E"), (0x09, "F", "F"),
    (0x0A, "G", "G"), (0x0B, "H", "H"), (0x0C, "I", "I"), (0x0D, "J", "J"), (0x0E, "K", "K"), (0x0F, "L", "L"),
    (0x10, "M", "M"), (0x11, "N", "N"), (0x12, "O", "O"), (0x13, "P", "P"), (0x14, "Q", "Q"), (0x15, "R", "R"),
    (0x16, "S", "S"), (0x17, "T", "T"), (0x18, "U", "U"), (0x19, "V", "V"), (0x1A, "W", "W"), (0x1B, "X", "X"),
    (0x1C, "Y", "Y"), (0x1D, "Z", "Z"),
    (0x1E, "1", "1"), (0x1F, "2", "2"), (0x20, "3", "3"), (0x21, "4", "4"), (0x22, "5", "5"), (0x23, "6", "6"),
    (0x24, "7", "7"), (0x25, "8", "8"), (0x26, "9", "9"), (0x27, "0", "0"),
    (0x35, "`", "Backtick"), (0x2D, "-", "Minus"), (0x2E, "=", "Equals"), (0x2F, "[", "Left bracket"),
    (0x30, "]", "Right bracket"), (0x31, "\\", "Backslash"), (0x33, ";", "Semicolon"), (0x34, "'", "Quote"),
    (0x36, ",", "Comma"), (0x37, ".", "Period"), (0x38, "/", "Slash"), (0x64, "ISO \\", "The extra key next to left Shift on ISO keyboards"),
    (0x32, "ISO #", "The extra key next to Enter on ISO keyboards"),
];

pub const CONTROL: &[Entry] = &[
    (0x29, "Esc", "Escape"), (0x2B, "Tab", "Tab"), (0x39, "Caps", "Caps Lock"), (0x2C, "Space", "Space"),
    (0x28, "Enter", "Enter"), (0x2A, "Bksp", "Backspace"), (0x4C, "Del", "Delete"), (0x49, "Ins", "Insert"),
    (0x4A, "Home", "Home"), (0x4D, "End", "End"), (0x4B, "PgUp", "Page Up"), (0x4E, "PgDn", "Page Down"),
    (0x52, "Up", "Arrow up"), (0x51, "Down", "Arrow down"), (0x50, "Left", "Arrow left"), (0x4F, "Right", "Arrow right"),
    (0xE0, "Ctrl", "Left Ctrl"), (0xE1, "Shift", "Left Shift"), (0xE2, "Alt", "Left Alt"), (0xE3, "Win", "Left Win (Super)"),
    (0xE4, "RCtrl", "Right Ctrl"), (0xE5, "RShift", "Right Shift"), (0xE6, "AltGr", "Right Alt (AltGr)"), (0xE7, "RWin", "Right Win (Super)"),
    (0x46, "PrtSc", "Print Screen"), (0x47, "ScrLk", "Scroll Lock"), (0x48, "Pause", "Pause"), (0x65, "Menu", "Menu (right-click menu)"),
];

pub const FUNCTION: &[Entry] = &[
    (0x3A, "F1", "F1"), (0x3B, "F2", "F2"), (0x3C, "F3", "F3"), (0x3D, "F4", "F4"), (0x3E, "F5", "F5"), (0x3F, "F6", "F6"),
    (0x40, "F7", "F7"), (0x41, "F8", "F8"), (0x42, "F9", "F9"), (0x43, "F10", "F10"), (0x44, "F11", "F11"), (0x45, "F12", "F12"),
    (0x68, "F13", "F13"), (0x69, "F14", "F14"), (0x6A, "F15", "F15"), (0x6B, "F16", "F16"), (0x6C, "F17", "F17"), (0x6D, "F18", "F18"),
    (0x6E, "F19", "F19"), (0x6F, "F20", "F20"), (0x70, "F21", "F21"), (0x71, "F22", "F22"), (0x72, "F23", "F23"), (0x73, "F24", "F24"),
];

pub const NUMPAD: &[Entry] = &[
    (0x53, "Num", "Num Lock"), (0x54, "Num /", "Number pad /"), (0x55, "Num *", "Number pad *"), (0x56, "Num -", "Number pad -"),
    (0x57, "Num +", "Number pad +"), (0x58, "NEnter", "Number pad Enter"), (0x63, "Num .", "Number pad ."), (0x67, "Num =", "Number pad ="),
    (0x62, "Num 0", "Number pad 0"), (0x59, "Num 1", "Number pad 1"), (0x5A, "Num 2", "Number pad 2"), (0x5B, "Num 3", "Number pad 3"),
    (0x5C, "Num 4", "Number pad 4"), (0x5D, "Num 5", "Number pad 5"), (0x5E, "Num 6", "Number pad 6"), (0x5F, "Num 7", "Number pad 7"),
    (0x60, "Num 8", "Number pad 8"), (0x61, "Num 9", "Number pad 9"),
];

pub const MEDIA: &[Entry] = &[
    (0xA8, "Mute", "Mute"), (0xAA, "Vol-", "Volume down"), (0xA9, "Vol+", "Volume up"), (0xAE, "Play", "Play / pause"),
    (0xAC, "Prev", "Previous track"), (0xAB, "Next", "Next track"), (0xAD, "Stop", "Stop the music"), (0xBC, "Rewind", "Rewind"),
    (0xBB, "Forwd", "Fast forward"), (0xB0, "Eject", "Eject"), (0xAF, "Player", "Open the music player"),
];

pub const SYSTEM: &[Entry] = &[
    (0xBE, "Scr-", "Screen brightness down"), (0xBD, "Scr+", "Screen brightness up"), (0xB2, "Calc", "Calculator"), (0xB1, "Mail", "Mail"),
    (0xB3, "Files", "File manager"), (0xB4, "Search", "Web search"), (0xB5, "WHome", "Browser: home page"), (0xB6, "WBack", "Browser: back"),
    (0xB7, "WFwd", "Browser: forward"), (0xB8, "WStop", "Browser: stop"), (0xB9, "WRefr", "Browser: refresh"), (0xBA, "WFav", "Browser: bookmarks"),
    (0xA6, "Sleep", "Put the computer to sleep"), (0xA7, "Wake", "Wake the computer"), (0xA5, "Power", "Computer power button"),
];

pub const MOUSE: &[Entry] = &[
    (0xD1, "Click", "Left click"), (0xD2, "RClick", "Right click"), (0xD3, "MClick", "Middle click"), (0xD4, "MBack", "Mouse back"),
    (0xD5, "MFwd", "Mouse forward"), (0xCD, "M Up", "Move the pointer up"), (0xCE, "M Down", "Move the pointer down"),
    (0xCF, "M Left", "Move the pointer left"), (0xD0, "M Right", "Move the pointer right"), (0xD9, "WhUp", "Scroll up"),
    (0xDA, "WhDn", "Scroll down"), (0xDB, "WhLt", "Scroll left"), (0xDC, "WhRt", "Scroll right"), (0xDD, "Slow", "Pointer speed: slow"),
    (0xDE, "Medium", "Pointer speed: medium"), (0xDF, "Fast", "Pointer speed: fast"),
];

pub const LIGHTS: &[Entry] = &[
    (0x7820, "Light", "Lights on / off"), (0x7821, "Effect+", "Next light effect"), (0x7822, "Effect-", "Previous light effect"),
    (0x7827, "Lgt+", "Lights brighter"), (0x7828, "Lgt-", "Lights darker"), (0x7823, "Hue+", "Next light color"), (0x7824, "Hue-", "Previous light color"),
    (0x7825, "Sat+", "Light color stronger"), (0x7826, "Sat-", "Light color paler"), (0x7829, "Spd+", "Light effect faster"), (0x782A, "Spd-", "Light effect slower"),
];

/// Keychron's own keys (`keychron_common.h`; this order holds for the wireless boards without
/// lock-screen keys, such as the V6 Max).
pub const KEYCHRON: &[Entry] = &[
    (0x7E0B, "BT 1", "Bluetooth device 1 (hold to pair)"), (0x7E0C, "BT 2", "Bluetooth device 2 (hold to pair)"), (0x7E0D, "BT 3", "Bluetooth device 3 (hold to pair)"),
    (0x7E0E, "2.4G", "2.4 GHz receiver (hold to pair)"), (0x7E0F, "Batt", "Show the battery level on the number keys"),
    (0x7E00, "LOpt", "Left Option (Mac)"), (0x7E01, "ROpt", "Right Option (Mac)"), (0x7E02, "LCmd", "Left Command (Mac)"), (0x7E03, "RCmd", "Right Command (Mac)"),
    (0x7E04, "MCtl", "Mission Control (Mac)"), (0x7E05, "LPad", "Launchpad (Mac)"), (0x7E08, "Shot", "Screenshot (Mac)"), (0x7E0A, "Siri", "Siri (Mac)"),
    (0x7E06, "Tasks", "Task view (Windows: Win+Tab)"), (0x7E07, "Explr", "File Explorer (Win+E)"), (0x7E09, "Cortna", "Cortana (Win+C)"),
];

pub const SPECIAL: &[Entry] = &[
    (0x7013, "NKRO", "N-key rollover on / off (any number of keys at once)"), (0x7C16, "EscGrv", "Esc, and ` together with Shift or Win"),
    (0x7C1A, "Shft (", "Left Shift, and ( when tapped"), (0x7C1B, "Shft )", "Right Shift, and ) when tapped"),
    (0x7C18, "Ctrl (", "Left Ctrl, and ( when tapped"), (0x7C19, "Ctrl )", "Right Ctrl, and ) when tapped"),
    (0x7C1E, "ShfEnt", "Right Shift, and Enter when tapped"), (0x7009, "Win on", "Switch the Win key on"), (0x700A, "Win off", "Switch the Win key off"),
    (0x700B, "WinLck", "Switch the Win key on / off"),
];

const LISTS: [&[Entry]; 10] = [LETTERS, CONTROL, FUNCTION, NUMPAD, MEDIA, SYSTEM, MOUSE, LIGHTS, KEYCHRON, SPECIAL];

fn entry(code: u16) -> Option<&'static Entry> {
    LISTS.iter().flat_map(|l| l.iter()).find(|e| e.0 == code)
}

/// Keys that start the firmware update mode or wipe the keyboard when pressed. Never offered,
/// never written.
pub fn dangerous(code: u16) -> bool {
    matches!(code, 0x7C00 | 0x7C03 | 0x7C04)
}

// -------------------------------------------------------- keys with a number

/// The modifiers in a combo or hold-tap, as the firmware's bits.
pub const MODS: [(u8, &str); 4] = [(1, "Ctrl"), (2, "Shift"), (4, "Alt"), (8, "Win")];
const RIGHT: u8 = 0x10;

/// A key together with modifiers, e.g. Ctrl+Shift+Esc.
pub fn combo(mods: u8, key: u8) -> u16 {
    if mods == 0 { u16::from(key) } else { u16::from(mods & 0x1F) << 8 | u16::from(key) }
}

/// `mods` while held, `key` when tapped.
pub fn mod_tap(mods: u8, key: u8) -> u16 {
    0x2000 | u16::from(mods & 0x1F) << 8 | u16::from(key)
}

/// `layer` while held, `key` when tapped. Only layers 0-15 fit.
pub fn layer_tap(layer: u8, key: u8) -> u16 {
    0x4000 | u16::from(layer & 0xF) << 8 | u16::from(key)
}

pub fn macro_key(slot: usize) -> u16 {
    0x7700 + slot as u16
}

/// (first code, keycap, what it does); add the layer to the code.
pub const LAYER_KEYS: [(u16, &str, &str); 6] = [
    (0x5220, "Fn", "while held"),
    (0x5260, "Tg", "on / off"),
    (0x5200, "To", "switch to it"),
    (0x5280, "Once", "for the next key only"),
    (0x52C0, "FnTg", "while held, or tap five times to stay"),
    (0x5240, "Base", "make it the base layer"),
];

fn mod_names(mods: u8) -> String {
    let names: Vec<&str> = MODS.iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect();
    format!("{}{}", if mods & RIGHT != 0 { "Right " } else { "" }, names.join("+"))
}

enum Kind {
    Plain(&'static Entry),
    Combo(u8, u8),
    ModTap(u8, u8),
    LayerTap(u8, u8),
    Layer(&'static (u16, &'static str, &'static str), u16),
    Macro(u16),
    Unknown,
}

fn kind(code: u16) -> Kind {
    let (hi, lo) = ((code >> 8) as u8 & 0x1F, code as u8);
    match code {
        0x0100..=0x1FFF => Kind::Combo(hi, lo),
        0x2000..=0x3FFF => Kind::ModTap(hi, lo),
        0x4000..=0x4FFF => Kind::LayerTap(hi & 0xF, lo),
        0x5200..=0x529F | 0x52C0..=0x52DF => {
            LAYER_KEYS.iter().find(|k| k.0 == code & !0x1F).map_or(Kind::Unknown, |k| Kind::Layer(k, code & 0x1F))
        }
        0x7700..=0x777F => Kind::Macro(code - 0x7700),
        _ => entry(code).map_or(Kind::Unknown, Kind::Plain),
    }
}

/// Short text for a keycap.
pub fn cap(code: u16) -> String {
    match code {
        NONE | PASS => return String::new(),
        _ => {}
    }
    match kind(code) {
        Kind::Plain(e) => e.1.into(),
        Kind::Combo(m, k) => {
            let first: String = MODS.iter().filter(|x| m & x.0 != 0).map(|x| &x.1[..1]).collect();
            format!("{first}+{}", cap(k.into()))
        }
        Kind::ModTap(_, k) | Kind::LayerTap(_, k) => format!("{}…", cap(k.into())),
        Kind::Layer(k, n) => format!("{}{n}", k.1),
        Kind::Macro(n) => format!("M{}", n + 1),
        Kind::Unknown => format!("{code:04X}"),
    }
}

/// What a key does, in words.
pub fn describe(code: u16) -> String {
    match code {
        NONE => return "Nothing".into(),
        PASS => return "Same as the layer below".into(),
        _ => {}
    }
    match kind(code) {
        Kind::Plain(e) => e.2.into(),
        Kind::Combo(m, 0) => mod_names(m),
        Kind::Combo(m, k) => format!("{}+{}", mod_names(m), describe(k.into())),
        Kind::ModTap(m, k) => format!("{} when tapped, {} while held", describe(k.into()), mod_names(m)),
        Kind::LayerTap(l, k) => format!("{} when tapped, layer {l} while held", describe(k.into())),
        Kind::Layer(k, n) => format!("Layer {n}: {}", k.2),
        Kind::Macro(n) => format!("Macro {}", n + 1),
        Kind::Unknown => format!("Another function (code {code:04X})"),
    }
}

/// The plain key a code types, also when that is only one of its jobs.
fn types(code: u16) -> Option<u8> {
    match kind(code) {
        Kind::Plain(_) => u8::try_from(code).ok(),
        Kind::ModTap(_, k) | Kind::LayerTap(_, k) => Some(k),
        _ => None,
    }
}

/// What someone would miss: keys `old` has and `new` doesn't have anywhere. Both are base
/// layers with nothing left that shows through.
pub fn lost(old: &[u16], new: &[u16]) -> Vec<String> {
    let has = |l: &[u16], keys: &[u8]| l.iter().any(|c| types(*c).is_some_and(|k| keys.contains(&k)));
    const MUST: [(&[u8], &str); 8] = [
        (&[0x29], "Escape"), (&[0x28], "Enter"), (&[0x2C], "Space"), (&[0x2A], "Backspace"), (&[0x2B], "Tab"),
        (&[0xE0, 0xE4], "Ctrl"), (&[0xE1, 0xE5], "Shift"), (&[0xE2, 0xE6], "Alt"),
    ];
    let mut out: Vec<String> = MUST.iter().filter(|m| has(old, m.0) && !has(new, m.0)).map(|m| m.1.into()).collect();
    // letters and digits
    out.extend((0x04..=0x27).filter(|k| has(old, &[*k]) && !has(new, &[*k])).map(|k| cap(k.into())));
    let layer = |l: &[u16]| l.iter().any(|c| matches!(kind(*c), Kind::Layer(..) | Kind::LayerTap(..)));
    if layer(old) && !layer(new) {
        out.push("Fn".into());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_read_well() {
        for (code, c, d) in [
            (0x04, "A", "A"),
            (combo(3, 0x29), "CS+Esc", "Ctrl+Shift+Escape"),
            (mod_tap(1, 0x39), "Caps…", "Caps Lock when tapped, Ctrl while held"),
            (layer_tap(3, 0x2C), "Space…", "Space when tapped, layer 3 while held"),
            (0x5223, "Fn3", "Layer 3: while held"),
            (macro_key(0), "M1", "Macro 1"),
            (0x7E0F, "Batt", "Show the battery level on the number keys"),
            (0x7C50, "7C50", "Another function (code 7C50)"),
            (NONE, "", "Nothing"),
        ] {
            assert_eq!((cap(code).as_str(), describe(code).as_str()), (c, d), "{code:#x}");
        }
        assert_eq!(combo(0, 4), 4);
    }

    #[test]
    fn the_lists_have_no_doubles_and_nothing_dangerous() {
        let mut all: Vec<u16> = LISTS.iter().flat_map(|l| l.iter()).map(|e| e.0).collect();
        assert!(!all.iter().any(|c| dangerous(*c)));
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
    }

    #[test]
    fn important_keys_that_go_away_are_named() {
        let old = [0x29, 0x28, 0x04, 0x05, 0x1E, 0xE1, 0xE5, 0x5223, 0x3A];
        let change = |i: usize, to| {
            let mut new = old;
            new[i] = to;
            lost(&old, &new)
        };
        assert!(lost(&old, &old).is_empty());
        assert_eq!(change(0, 4), ["Escape"]);
        assert_eq!(change(1, 0), ["Enter"]);
        assert_eq!(change(3, 0), ["B"]);
        assert_eq!(change(7, 4), ["Fn"]);
        // one Shift is enough, F1 isn't that important, and a second job counts
        assert!(change(5, 0).is_empty() && change(8, 0).is_empty());
        assert!(change(0, mod_tap(1, 0x29)).is_empty());
        // swapping two keys loses neither
        let mut swapped = old;
        swapped.swap(0, 1);
        assert!(lost(&old, &swapped).is_empty());
    }

    #[test]
    fn every_code_has_a_text() {
        for code in 0..=u16::MAX {
            let _ = cap(code);
            assert!(!describe(code).is_empty(), "{code:#x}");
        }
    }
}
