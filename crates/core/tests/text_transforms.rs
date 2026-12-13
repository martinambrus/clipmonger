use clipmonger_core::text_transform::TextTransform;

#[test]
fn every_paste_transform_preserves_or_changes_only_its_text() {
    for (name, input, expected) in [
        ("plain", "  Straße\r\nǆ  ", "  Straße\r\nǆ  "),
        ("trim", "\u{a0} Straße \r\n", "Straße"),
        ("upper", "straße ǆ é", "STRASSE Ǆ É"),
        ("lower", "STRAẞE Ǆ É", "straße ǆ é"),
        (
            "title",
            "  hELLO\t'ǆUNGLE\r\nstraße",
            "  Hello\t'Ǆungle\r\nStraße",
        ),
        (
            "sentence",
            "  hELLO.\r\nǆUNGLE!  STRAẞE?\tÉLAN.abc",
            "  Hello.\r\nǄungle!  Straße?\tÉlan.abc",
        ),
        (
            "one_line",
            "  a   b \t\r\n \n c\t d \r e  ",
            "a   b c\t d e",
        ),
        ("one_line", "a \u{2028} b\u{85}c\u{2029} d", "a b c d"),
        (
            "no_blank_lines",
            "\r\n a \r\n \t\r\nb\r\n\r\n",
            " a \r\nb\r\n",
        ),
        ("no_blank_lines", "\n\t\na\n \nb", "a\nb"),
        ("no_blank_lines", "a\r \rb\r", "a\rb\r"),
    ] {
        let transform = TextTransform::parse(name).unwrap();
        assert_eq!(transform.as_str(), name);
        assert_eq!(transform.apply(input), expected, "{name}: {input:?}");
    }
}

#[test]
fn empty_and_whitespace_inputs_and_unknown_names() {
    for name in [
        "plain",
        "trim",
        "upper",
        "lower",
        "title",
        "sentence",
        "one_line",
        "no_blank_lines",
    ] {
        let transform = TextTransform::parse(name).unwrap();
        assert_eq!(transform.apply(""), "", "{name}");
    }
    assert_eq!(
        TextTransform::parse("one_line").unwrap().apply("\t\r\n "),
        ""
    );
    assert_eq!(
        TextTransform::parse("no_blank_lines")
            .unwrap()
            .apply("\t\r\n "),
        ""
    );
    for unknown in ["", "UPPER", "unknown"] {
        assert!(TextTransform::parse(unknown).is_none());
    }
}

#[test]
fn case_actions_preserve_crlf_and_word_spacing() {
    for (name, expected) in [
        ("upper", "  HELLO\r\nWORLD\tǄ  "),
        ("lower", "  hello\r\nworld\tǆ  "),
        ("title", "  Hello\r\nWorld\tǄ  "),
        ("sentence", "  Hello\r\nworld\tǆ  "),
    ] {
        assert_eq!(
            TextTransform::parse(name)
                .unwrap()
                .apply("  hELLO\r\nWORLD\tǆ  "),
            expected
        );
    }
}

#[test]
fn case_actions_consume_leading_digits_but_wait_over_punctuation() {
    for (transform, input, expected) in [
        (TextTransform::Title, "21st century", "21st Century"),
        (
            TextTransform::Sentence,
            "done. 5 minutes",
            "Done. 5 minutes",
        ),
        (TextTransform::Title, "(hello", "(Hello"),
        (TextTransform::Sentence, "(hello", "(Hello"),
    ] {
        assert_eq!(transform.apply(input), expected, "{transform:?}: {input}");
    }
}

#[test]
fn sentence_end_survives_closing_quotes_and_brackets() {
    for closing in ['"', '\'', ')', ']', '»', '”', '’'] {
        for punctuation in ['.', '!', '?'] {
            let input = format!("\"hi{punctuation}{closing} then");
            let expected = format!("\"Hi{punctuation}{closing} Then");
            assert_eq!(TextTransform::Sentence.apply(&input), expected);
        }
    }
    assert_eq!(TextTransform::Sentence.apply("(hi!)] then"), "(Hi!)] Then");
    assert_eq!(TextTransform::Sentence.apply("hi.x then"), "Hi.x then");
}
