//! Deterministic pseudo-random macros: parsing and running never panic and
//! finish quickly.

use std::time::{Duration, Instant};

use clipmonger_macrolib::{clip_site, parse, run, Action, Limits, Recorder, Stop};
use jiff::ZonedDateTime;

const PIECES: &[&str] = &[
    "[",
    "]",
    "=",
    "\"",
    "\"\"",
    "\\",
    "\\u",
    "\\n",
    "\\t",
    " ",
    "\r\n",
    "\n",
    "/",
    "$i",
    "%",
    "'",
    "0",
    "1",
    "7",
    "99999999999999999999",
    "-",
    "001024",
    "a",
    "A",
    "é",
    "€",
    "ß",
    "İ",
    "am/pm",
    "hh",
    "mmmm",
    "REPEAT",
    "TO",
    "REPLACE",
    "INPUT",
    "OUTPUT",
    "CLIPBOARD",
    "PASTE",
    "IGNORENL",
    "KEYS",
    "TAB",
    "ENTER",
    "KEY",
    "WAIT",
    "COPYWAIT",
    "RUN",
    "ENDRUN",
    "DATE",
    "CLIPBRD",
    "CLIPBRDCURRENT",
    "POPUPITEM",
    "INDEX",
    "TOCLIPBOARD",
    "PASTEDEFAULT",
    "DELETECLIP",
    "MOVECLIP",
    "CLEAR",
    "CLIPBOARDFIND",
    "CLIPBOARDFINDCASE",
    "CLIPBOARDUPPER",
    "CLIPBOARDCAPWORDS",
    "CLIPBOARDINVERSE",
    "TRIMCLIPBOARD",
    "STAYOPEN",
    "WINDOWSEARCH",
    "SELECTLEFT",
    "COPY",
    "PROMPT",
    "[TAB]",
    "[CLIPBRD]",
    "[RUN]",
    "[ENDRUN]",
    "[DATE=\"",
    "[CLIPBOARDFIND=\"",
    "[KEY=\"",
    "[INDEX=$i]",
    "[TOCLIPBOARD=",
    "[CLIPBRDCURRENT]",
    "[RUN]https://example.com/?q=",
    "[RUN]HtTp://h:8",
    "http://",
    ":",
    "@",
    "?",
    "#",
];

/// xorshift64.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }

    fn text(&mut self, pieces: usize) -> String {
        (0..pieces)
            .map(|_| PIECES[self.below(PIECES.len())])
            .collect()
    }
}

fn exercise(random: &mut Random, source: &str, now: &ZonedDateTime) {
    let program = parse(source);
    let history = vec![random.text(3), random.text(3)];
    let clipboard = (random.below(8) > 0).then(|| random.text(6));
    let mut recorder = Recorder::new(history, clipboard, now.clone())
        .with_clicked(random.below(3))
        .with_run_output(random.text(3));
    let limits = Limits {
        max_bytes: 1 << 16,
        ..Limits::default()
    };
    let result = run(&program, &mut recorder, &limits);
    if matches!(result, Err(Stop::Refused(_))) {
        assert_eq!(recorder.actions(), []);
    }
    for spec in program.runs() {
        assert!(
            source.contains(&spec.command),
            "command not from the source"
        );
    }
    for action in recorder.actions() {
        if let Action::Open(spec, address) = action {
            let site = clip_site(&spec.command).expect("a template");
            assert!(address.len() <= 8000);
            assert!(!address.contains(|c: char| c.is_whitespace() || c.is_control()));
            // The clip cannot change where the address leads.
            let (_, rest) = address.split_once("://").unwrap();
            assert_eq!(rest.split(['/', '?', '#']).next(), Some(site));
        }
    }
    assert!(recorder.pasted_text().len() <= 2 << 16);
    let _ = (program.needs(), program.key_presses());
}

#[test]
fn random_macros_do_not_panic() {
    let now = ZonedDateTime::now();
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let started = Instant::now();
    for _ in 0..40_000 {
        let pieces = 1 + random.below(30);
        let source = random.text(pieces);
        exercise(&mut random, &source, &now);
    }
    assert!(started.elapsed() < Duration::from_secs(120));
}

#[test]
fn very_long_macros_finish_quickly() {
    let now = ZonedDateTime::now();
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let mut sources: Vec<String> = [
        "[",
        "[TAB",
        "[TAB ",
        "[TAB \"",
        "[RUN]",
        "[RUN]x",
        "[RUN][",
        "[RUN]http://a/[CLIPBRD]",
        "[ENDRUN",
        "[a",
        "]",
        "\"",
        "[PROMPT ",
        "[TAB=1]",
        "[DATE=\"%20A\"]",
        "[INDEX=$i]",
        "[CLIPBOARDFIND=\"",
    ]
    .iter()
    .map(|piece| piece.repeat(100_000))
    .collect();
    sources.push(format!("[TAB {}]", "A=1 ".repeat(100_000)));
    sources.push(format!("[DATE=\"{}\"]", "d".repeat(300_000)));
    for _ in 0..20 {
        sources.push(random.text(50_000));
    }
    for source in &sources {
        let started = Instant::now();
        exercise(&mut random, source, &now);
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{} bytes took {:?}",
            source.len(),
            started.elapsed()
        );
    }
}

#[test]
fn any_clip_stays_data_in_a_web_address() {
    let now = ZonedDateTime::now();
    let mut random = Random(0x1234_5678_9abc_def1);
    let source = "[RUN]https://example.com:81/a?q=[CLIPBRD]#[CLIPBRDCURRENT][ENDRUN]";
    let program = parse(source);
    let mut opened = 0;
    for _ in 0..5_000 {
        let pieces = random.below(40);
        let clip = random.text(pieces) + " @\u{0}\u{2028}\u{1F600}";
        let mut recorder = Recorder::new(Vec::new(), Some(clip), now.clone());
        run(&program, &mut recorder, &Limits::default()).unwrap();
        let [Action::Open(_, address)] = recorder.actions() else {
            panic!("not opened");
        };
        let tail = address
            .strip_prefix("https://example.com:81/a?q=")
            .expect("the fixed start");
        assert!(
            tail.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~%#".contains(&b)),
            "{tail}"
        );
        assert_eq!(tail.matches('#').count(), 1);
        opened += 1;
    }
    assert_eq!(opened, 5_000);
}
