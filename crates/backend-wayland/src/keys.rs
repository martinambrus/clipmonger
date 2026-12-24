//! Key names to evdev codes (pure), read from the XKB keymap that is in force.
//!
//! Only the first layout's base level is read, so that `a` is the key that
//! types `a` there, wherever the layout puts it. A key the layout only has on a
//! shifted level or in a later layout is refused.

use std::collections::HashMap;
use std::fmt::Write as _;

use clipmonger_platform::types::{Error, Result};

/// XKB keycodes are evdev codes plus this offset.
pub(crate) const XKB_OFFSET: u32 = 8;

/// The US keys of [`keymap_text`]: evdev code and keysyms.
const US: &[(u32, &str)] = &[
    (1, "Escape"),
    (2, "1"),
    (3, "2"),
    (4, "3"),
    (5, "4"),
    (6, "5"),
    (7, "6"),
    (8, "7"),
    (9, "8"),
    (10, "9"),
    (11, "0"),
    (12, "minus"),
    (13, "equal"),
    (14, "BackSpace"),
    (15, "Tab, ISO_Left_Tab"),
    (16, "q, Q"),
    (17, "w, W"),
    (18, "e, E"),
    (19, "r, R"),
    (20, "t, T"),
    (21, "y, Y"),
    (22, "u, U"),
    (23, "i, I"),
    (24, "o, O"),
    (25, "p, P"),
    (26, "bracketleft"),
    (27, "bracketright"),
    (28, "Return"),
    (29, "Control_L"),
    (30, "a, A"),
    (31, "s, S"),
    (32, "d, D"),
    (33, "f, F"),
    (34, "g, G"),
    (35, "h, H"),
    (36, "j, J"),
    (37, "k, K"),
    (38, "l, L"),
    (39, "semicolon"),
    (40, "apostrophe"),
    (41, "grave"),
    (42, "Shift_L"),
    (43, "backslash"),
    (44, "z, Z"),
    (45, "x, X"),
    (46, "c, C"),
    (47, "v, V"),
    (48, "b, B"),
    (49, "n, N"),
    (50, "m, M"),
    (51, "comma"),
    (52, "period"),
    (53, "slash"),
    (56, "Alt_L"),
    (57, "space"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (87, "F11"),
    (88, "F12"),
    (102, "Home"),
    (103, "Up"),
    (104, "Prior"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "Next"),
    (110, "Insert"),
    (111, "Delete"),
    (125, "Super_L"),
    (183, "F13"),
    (184, "F14"),
    (185, "F15"),
    (186, "F16"),
    (187, "F17"),
    (188, "F18"),
    (189, "F19"),
    (190, "F20"),
    (191, "F21"),
    (192, "F22"),
    (193, "F23"),
    (194, "F24"),
];

/// The XKB keymap the virtual keyboard uploads when the seat sends none: every
/// key a macro can name, on its usual US evdev code. The compositor compiles
/// it, resolving the `complete` types and compatibility includes.
#[must_use]
pub fn keymap_text() -> String {
    let mut codes = String::new();
    let mut symbols = String::new();
    for &(code, syms) in US {
        let xkb = code + XKB_OFFSET;
        let _ = writeln!(codes, "        <I{xkb}> = {xkb};");
        let _ = writeln!(symbols, "        key <I{xkb}> {{ [ {syms} ] }};");
    }
    for (name, code) in [("Control", 29), ("Shift", 42), ("Mod1", 56), ("Mod4", 125)] {
        let xkb = code + XKB_OFFSET;
        let _ = writeln!(symbols, "        modifier_map {name} {{ <I{xkb}> }};");
    }
    format!(
        "xkb_keymap {{\n\
         \x20   xkb_keycodes \"clipmonger\" {{\n\
         \x20       minimum = 8;\n\
         \x20       maximum = 255;\n\
         {codes}\
         \x20   }};\n\
         \x20   xkb_types \"clipmonger\" {{ include \"complete\" }};\n\
         \x20   xkb_compatibility \"clipmonger\" {{ include \"complete\" }};\n\
         \x20   xkb_symbols \"clipmonger\" {{\n\
         {symbols}\
         \x20   }};\n\
         }};\n"
    )
}

/// The keysym of a canonical key name or modifier, as XKB spells it.
fn keysym_name(key: &str) -> Result<&str> {
    let bad = || Error::Unsupported(format!("unsupported key '{key}'"));
    if key.len() == 1 && key.bytes().all(|b| b.is_ascii_lowercase()) {
        return Ok(key);
    }
    if let Some(digit) = key.strip_prefix("Digit") {
        return (digit.len() == 1 && digit.bytes().all(|b| b.is_ascii_digit()))
            .then_some(digit)
            .ok_or_else(bad);
    }
    if let Some(n) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(key).ok_or_else(bad);
    }
    Ok(match key {
        "ctrl" => "Control_L",
        "shift" => "Shift_L",
        "alt" => "Alt_L",
        "super" => "Super_L",
        "Space" => "space",
        "Tab" | "Escape" | "Delete" | "Insert" | "Home" | "End" => key,
        "Enter" => "Return",
        "Backspace" => "BackSpace",
        "PageUp" => "Prior",
        "PageDown" => "Next",
        "ArrowUp" => "Up",
        "ArrowDown" => "Down",
        "ArrowLeft" => "Left",
        "ArrowRight" => "Right",
        "Comma" => "comma",
        "Period" => "period",
        "Slash" => "slash",
        "Semicolon" => "semicolon",
        "Quote" => "apostrophe",
        "Backquote" => "grave",
        "Backslash" => "backslash",
        "Minus" => "minus",
        "Equal" => "equal",
        "BracketLeft" => "bracketleft",
        "BracketRight" => "bracketright",
        _ => return Err(bad()),
    })
}

/// The first keysym of the first layout in the body of a `key <..> {..}`.
fn base_symbol(body: &str) -> Option<&str> {
    // `[` also follows a name in `type[Group1]=`; a list of symbols does not.
    let (open, _) = body.match_indices('[').find(|&(at, _)| {
        let before = body[..at].trim_end();
        before.is_empty() || before.ends_with([',', '='])
    })?;
    body[open + 1..]
        .split([',', ']'])
        .next()
        .map(str::trim)
        .filter(|sym| !sym.is_empty())
}

/// Where each keysym sits in one keymap.
#[derive(Debug)]
pub struct KeyTable(HashMap<String, u32>);

impl KeyTable {
    /// Read the text of an XKB v1 keymap. Of two keys with one symbol the
    /// lower code wins.
    #[must_use]
    pub fn parse(keymap: &str) -> Self {
        let mut codes = HashMap::new();
        for line in keymap.lines() {
            let Some((name, rest)) = line
                .trim()
                .strip_prefix('<')
                .and_then(|l| l.split_once('>'))
            else {
                continue;
            };
            let code = rest.trim().strip_prefix('=').and_then(|rest| {
                let number = rest.trim().trim_end_matches(';');
                number.parse::<u32>().ok()?.checked_sub(XKB_OFFSET)
            });
            if let Some(code) = code {
                codes.insert(name, code);
            }
        }
        let mut table: HashMap<String, u32> = HashMap::new();
        for block in keymap.split("key <").skip(1) {
            let Some((name, rest)) = block.split_once('>') else {
                continue;
            };
            let body = rest.split("};").next().unwrap_or(rest);
            let body = body.trim_start().strip_prefix('{').unwrap_or(body);
            if let (Some(&code), Some(symbol)) = (codes.get(name), base_symbol(body)) {
                table
                    .entry(symbol.to_string())
                    .and_modify(|held| *held = (*held).min(code))
                    .or_insert(code);
            }
        }
        Self(table)
    }

    /// The evdev code of a canonical key name or modifier.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for unknown names and keys this keymap lacks.
    pub fn code(&self, key: &str) -> Result<u32> {
        self.0
            .get(keysym_name(key)?)
            .copied()
            .ok_or_else(|| Error::Unsupported(format!("no key for '{key}' on this keyboard")))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use clipmonger_platform::chord::parse;

    pub(crate) fn every_key() -> Vec<String> {
        let mut keys: Vec<String> = ('a'..='z').map(String::from).collect();
        keys.extend((0..10).map(|n| format!("Digit{n}")));
        keys.extend((1..=24).map(|n| format!("F{n}")));
        keys.extend(
            [
                "Space",
                "Tab",
                "Enter",
                "Escape",
                "Backspace",
                "Delete",
                "Insert",
                "Home",
                "End",
                "PageUp",
                "PageDown",
                "ArrowUp",
                "ArrowDown",
                "ArrowLeft",
                "ArrowRight",
                "Comma",
                "Period",
                "Slash",
                "Semicolon",
                "Quote",
                "Backquote",
                "Backslash",
                "Minus",
                "Equal",
                "BracketLeft",
                "BracketRight",
            ]
            .map(String::from),
        );
        keys
    }

    #[test]
    fn the_fallback_keymap_has_every_canonical_key_and_modifier() {
        let table = KeyTable::parse(&keymap_text());
        for key in every_key() {
            assert_eq!(parse(&key).unwrap().key, key, "not canonical");
            assert!(table.code(&key).is_ok(), "{key}");
        }
        for (name, code) in [("ctrl", 29), ("shift", 42), ("alt", 56), ("super", 125)] {
            assert_eq!(table.code(name).unwrap(), code);
        }
        assert_eq!(table.code("v").unwrap(), 47);
        assert_eq!(table.code("Insert").unwrap(), 110);
        for unknown in ["F25", "F0", "Digit", "A", "hyper"] {
            assert!(table.code(unknown).is_err(), "{unknown}");
        }
    }

    /// Lines as xkbcommon serialises a French first layout with a US second.
    const FRENCH: &str = "xkb_keymap {
xkb_keycodes \"(unnamed)\" {
	<AE01>               = 10;
	<AD01>               = 24;
	<AC01>               = 38;
	<AB01>               = 52;
	<LWIN>               = 133;
	<SUPR>               = 206;
	alias <AC12>         = <BKSL>;
};
xkb_symbols \"(unnamed)\" {
	name[Group1]=\"French\";
	key <AE01>               {	[       ampersand,               1 ] };
	key <AD01> {
		type= \"ALPHABETIC\",
		symbols[Group1]= [               a,               A ],
		symbols[Group2]= [               q,               Q ]
	};
	key <AC01> {
		type[Group1]= \"ALPHABETIC\",
		symbols[Group1]= [ q, Q ]
	};
	key <AB01>               {	[               w,               W ] };
	key <LWIN>               {	[         Super_L ] };
	key <SUPR>               {	[        NoSymbol,         Super_L ] };
	modifier_map Mod4 { <LWIN> };
};
};
";

    #[test]
    fn letters_follow_the_first_layout_of_the_keymap() {
        let table = KeyTable::parse(FRENCH);
        assert_eq!(table.code("a").unwrap(), 16);
        assert_eq!(table.code("q").unwrap(), 30);
        assert_eq!(table.code("w").unwrap(), 44);
        assert_eq!(table.code("super").unwrap(), 125);
        for absent in ["z", "Digit1", "ctrl"] {
            assert!(table.code(absent).is_err(), "{absent}");
        }
    }
}
