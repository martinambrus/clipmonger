//! The words for why a macro was refused or stopped. The service's own
//! sentences are English only, so every code has its text here.

use std::fmt::Write as _;

use crate::strings;

/// Every code a macro can be refused or stopped with.
pub const CODES: &[(&str, &str)] = &[
    ("run_has_insert", "macro.code_run_has_insert"),
    ("needs_clip", "macro.code_needs_clip"),
    ("bad_key", "macro.code_bad_key"),
    ("own_hotkey", "macro.code_own_hotkey"),
    ("too_many_keys", "macro.code_too_many_keys"),
    ("move_not_to_top", "macro.code_move_not_to_top"),
    ("bad_number", "macro.code_bad_number"),
    ("bad_run", "macro.code_bad_run"),
    ("cancelled", "macro.code_cancelled"),
    ("timeout", "macro.code_timeout"),
    ("too_large", "macro.code_too_large"),
    ("no_such_clip", "macro.code_no_such_clip"),
    ("no_clipboard", "macro.code_no_clipboard"),
    ("copy_timeout", "macro.code_copy_timeout"),
    ("copy_refused", "macro.code_copy_refused"),
    ("focus_changed", "macro.code_focus_changed"),
    ("run_failed", "macro.code_run_failed"),
    ("run_timeout", "macro.code_run_timeout"),
    ("address_too_long", "macro.code_address_too_long"),
    ("failed", "macro.code_failed"),
    ("unavailable", "macro.code_unavailable"),
    ("unsupported", "macro.code_unsupported"),
    ("no_target", "macro.code_no_target"),
    ("paste_off", "macro.code_paste_off"),
    ("not_capturing", "macro.code_not_capturing"),
    ("programs_blocked", "macro.code_programs_blocked"),
    ("bad_scheme", "macro.code_bad_scheme"),
    ("bad_command", "macro.code_bad_command"),
    ("extension_outdated", "macro.code_extension_outdated"),
    ("not_allowed", "macro.code_not_allowed"),
    ("elevated", "macro.code_elevated"),
    ("secure_input", "macro.code_secure_input"),
    ("accessibility", "macro.code_accessibility"),
    ("script_off", "macro.code_script_off"),
    ("alert_unanswered", "macro.code_alert_unanswered"),
    ("script_syntax", "macro.code_script_syntax"),
    ("script_reference", "macro.code_script_reference"),
    ("script_type", "macro.code_script_type"),
    ("script_range", "macro.code_script_range"),
    ("script_other", "macro.code_script_other"),
    ("script_memory", "macro.code_script_memory"),
    ("script_stack", "macro.code_script_stack"),
    ("script_time", "macro.code_script_time"),
    ("script_crashed", "macro.code_script_crashed"),
    (
        "script_unknown_command",
        "macro.code_script_unknown_command",
    ),
    ("script_too_many_calls", "macro.code_script_too_many_calls"),
    ("run_name_twice", "macro.code_run_name_twice"),
];

/// `text` with every control, line-break and text-direction character
/// written out, so that a command reads as what runs.
#[must_use]
pub fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        push_visible(&mut shown, c);
    }
    shown
}

/// [`visible`] for a group or permanent name: the marks that only shape an
/// emoji stay, so that the emoji in a name is drawn as one.
#[must_use]
pub fn visible_name(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut shown = String::with_capacity(text.len());
    let mut flag_tags = 0..0;
    for (at, &c) in chars.iter().enumerate() {
        if c == '\u{1f3f4}' {
            // Only the three recommended subdivision flags may hide tags.
            if matches!(
                chars.get(at + 1..at + 7),
                Some(
                    [
                        '\u{e0067}',
                        '\u{e0062}',
                        '\u{e0065}',
                        '\u{e006e}',
                        '\u{e0067}',
                        '\u{e007f}'
                    ] | [
                        '\u{e0067}',
                        '\u{e0062}',
                        '\u{e0073}',
                        '\u{e0063}',
                        '\u{e0074}',
                        '\u{e007f}'
                    ] | [
                        '\u{e0067}',
                        '\u{e0062}',
                        '\u{e0077}',
                        '\u{e006c}',
                        '\u{e0073}',
                        '\u{e007f}'
                    ]
                )
            ) {
                flag_tags = at + 1..at + 7;
            }
        }
        if flag_tags.contains(&at) || shapes_emoji(&chars, at) {
            shown.push(c);
        } else {
            push_visible(&mut shown, c);
        }
    }
    shown
}

/// A prefix of a [`visible_name`] result, at most `max` characters long.
/// A subdivision flag stays whole so its tags never lose their flag.
#[must_use]
pub fn name_prefix(shown: &str, max: usize) -> &str {
    let end = shown
        .char_indices()
        .nth(max)
        .map_or(shown.len(), |(at, _)| at);
    let prefix = &shown[..end];
    let Some(flag) = prefix.rfind('\u{1f3f4}') else {
        return prefix;
    };
    if shown[end..].starts_with(|c| matches!(c, '\u{e0061}'..='\u{e007a}' | '\u{e007f}'))
        && prefix[flag + '\u{1f3f4}'.len_utf8()..]
            .chars()
            .all(|c| matches!(c, '\u{e0061}'..='\u{e007a}'))
    {
        return &prefix[..flag];
    }
    prefix
}

fn push_visible(shown: &mut String, c: char) {
    if c.is_control()
        // Unicode default ignorables and hidden format marks, plus line separators.
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
    {
        let _ = write!(shown, "<U+{:04X}>", u32::from(c));
    } else {
        shown.push(c);
    }
}

/// Whether the character at `at` is a variation selector or a joiner that
/// does its work on the emoji around it.
fn shapes_emoji(chars: &[char], at: usize) -> bool {
    let before = |back: usize| at.checked_sub(back).map(|i| chars[i]);
    let after = |on: usize| chars.get(at + on).copied();
    match chars[at] {
        selector @ ('\u{fe0e}' | '\u{fe0f}') => {
            before(1).is_some_and(is_emoji)
                || (selector == '\u{fe0f}'
                    && matches!(before(1), Some('0'..='9' | '#' | '*'))
                    && after(1) == Some('\u{20e3}'))
        }
        '\u{200d}' => {
            let joined = match before(1) {
                Some('\u{fe0f}') => before(2),
                other => other,
            };
            joined.is_some_and(is_emoji) && after(1).is_some_and(is_emoji)
        }
        _ => false,
    }
}

fn is_emoji(c: char) -> bool {
    matches!(c,
        '\u{a9}' | '\u{ae}' | '\u{203c}' | '\u{2049}' | '\u{2122}' | '\u{2139}'
        | '\u{2194}'..='\u{21aa}' | '\u{231a}'..='\u{23ff}' | '\u{24c2}'
        | '\u{25aa}'..='\u{27bf}' | '\u{2934}' | '\u{2935}' | '\u{2b05}'..='\u{2b55}'
        | '\u{3030}' | '\u{303d}' | '\u{3297}' | '\u{3299}' | '\u{1f000}'..='\u{1faff}')
}

/// [`visible`] for a message of several lines: its line breaks stay.
#[must_use]
pub fn visible_lines(text: &str) -> String {
    text.split('\n')
        .map(|line| visible(line.strip_suffix('\r').unwrap_or(line)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The sentence for `code`; a general one for a code this version lacks.
#[must_use]
pub fn reason(code: &str) -> &'static str {
    let id = CODES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or("macro.code_other", |(_, id)| id);
    strings::text(id)
}

/// `sentence`, with the place in the script where the service knows it.
#[must_use]
pub fn placed(sentence: &str, line: Option<u64>, column: Option<u64>) -> String {
    let Some(line) = line else {
        return sentence.to_string();
    };
    let id = match column {
        Some(_) => "macro.script_position",
        None => "macro.script_position_line",
    };
    strings::text(id)
        .replace("{line}", &line.to_string())
        .replace("{column}", &column.unwrap_or_default().to_string())
        // Last, so that nothing in the sentence is taken for a placeholder.
        .replace("{reason}", sentence)
}

#[cfg(test)]
mod tests {
    use super::visible_name;

    #[test]
    fn a_name_keeps_the_marks_that_shape_an_emoji() {
        for name in [
            "\u{2714}\u{fe0f} Done",
            "\u{a9}\u{fe0e}",
            "1\u{fe0f}\u{20e3} first",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
            "\u{1f469}\u{1f3fd}\u{200d}\u{2695}\u{fe0f}",
        ] {
            assert_eq!(visible_name(name), name);
        }
    }

    #[test]
    fn a_name_writes_out_direction_and_invisible_marks() {
        for (name, shown) in [
            ("a\u{202e}b\u{200b}", "a<U+202E>b<U+200B>"),
            ("a\u{fe0f}", "a<U+FE0F>"),
            ("1\u{fe0f}", "1<U+FE0F>"),
            ("\u{200d}", "<U+200D>"),
            ("a\u{200d}b", "a<U+200D>b"),
            ("\u{1f468}\u{200d}", "\u{1f468}<U+200D>"),
            ("\u{200d}\u{1f468}", "<U+200D>\u{1f468}"),
            ("\u{2714}\u{fe0f}\u{fe0f}", "\u{2714}\u{fe0f}<U+FE0F>"),
            ("two\nlines", "two<U+000A>lines"),
        ] {
            assert_eq!(visible_name(name), shown);
        }
    }

    #[test]
    fn visible_format_signs_pass_through_unchanged() {
        let ranges = [
            (0x0600, 0x0605),
            (0x06dd, 0x06dd),
            (0x070f, 0x070f),
            (0x0890, 0x0891),
            (0x08e2, 0x08e2),
            (0x110bd, 0x110bd),
            (0x110cd, 0x110cd),
            (0x13430, 0x1343f),
        ];
        for (start, end) in ranges {
            for point in start..=end {
                let sign = char::from_u32(point).unwrap();
                let text = format!("a{sign}b");
                assert_eq!(super::visible(&text), text, "U+{point:04X}");
                assert_eq!(visible_name(&text), text, "U+{point:04X}");
                assert_eq!(super::visible_lines(&text), text, "U+{point:04X}");
            }
        }
    }

    #[test]
    fn unicode_default_ignorables_and_hidden_format_marks_are_written_out() {
        // Unicode 17.0.0: default ignorables and Cf, excluding visible signs.
        let ranges = [
            (0x00ad, 0x00ad),
            (0x034f, 0x034f),
            (0x061c, 0x061c),
            (0x115f, 0x1160),
            (0x17b4, 0x17b5),
            (0x180b, 0x180f),
            (0x200b, 0x200f),
            (0x202a, 0x202e),
            (0x2060, 0x206f),
            (0x3164, 0x3164),
            (0xfe00, 0xfe0f),
            (0xfeff, 0xfeff),
            (0xffa0, 0xffa0),
            (0xfff0, 0xfffb),
            (0x1bca0, 0x1bca3),
            (0x1d173, 0x1d17a),
            (0xe0000, 0xe0fff),
        ];
        let mut missed = Vec::new();
        for (start, end) in ranges {
            for point in start..=end {
                let c = char::from_u32(point).unwrap().to_string();
                let expected = format!("<U+{point:04X}>");
                if super::visible(&c) != expected
                    || visible_name(&c) != expected
                    || super::visible_lines(&c) != expected
                {
                    missed.push(expected);
                }
            }
        }
        assert!(
            missed.is_empty(),
            "{} code points not written out; first 32: {:?}",
            missed.len(),
            &missed[..missed.len().min(32)]
        );
    }

    #[test]
    fn subdivision_flags_keep_only_recommended_regions() {
        let flag = |region: &str| {
            let tags: String = region
                .chars()
                .map(|c| char::from_u32(u32::from(c) + 0xe0000).unwrap())
                .collect();
            format!("\u{1f3f4}{tags}\u{e007f}")
        };
        for region in ["gbeng", "gbsct", "gbwls"] {
            let name = flag(region);
            assert_eq!(visible_name(&name), name);
        }
        for region in ["hiddenwordsbehindaflag", "g", "usca"] {
            let name = flag(region);
            assert_eq!(visible_name(&name), super::visible(&name), "{region}");
        }
        let pair = format!("{}{}", flag("gbeng"), flag("gbsct"));
        assert_eq!(visible_name(&pair), pair);
        let mixed = format!("{}{}", flag("gbwls"), flag("usca"));
        assert_eq!(
            visible_name(&mixed),
            format!("{}{}", flag("gbwls"), super::visible(&flag("usca")))
        );
    }

    #[test]
    fn subdivision_flags_keep_only_well_formed_tag_sequences() {
        let scotland = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}";
        assert_eq!(visible_name(scotland), scotland);
        assert_eq!(
            visible_name(&format!("{scotland} name")),
            format!("{scotland} name")
        );
        for bad in [
            "\u{e0067}\u{e0062}\u{e007f}",
            "\u{1f3f4}\u{e0067}\u{e0062}",
            "\u{1f3f4}\u{e007f}",
            "\u{1f3f4}\u{e0067}x\u{e007f}",
            "\u{1f3f4}\u{e0067}\u{e0020}\u{e007f}",
            "\u{1f3f4}\u{e0067}\u{e0042}\u{e007f}",
        ] {
            assert_eq!(visible_name(bad), super::visible(bad));
        }
        assert_eq!(
            visible_name(&format!("{scotland}\u{e0061}")),
            format!("{scotland}<U+E0061>")
        );
        assert!(super::visible(scotland).contains("<U+E0067>"));
    }
}
