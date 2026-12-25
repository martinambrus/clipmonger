//! Source text to steps. One forward pass without recursion.

use std::fmt;

use crate::actions::{ClipRef, Key, Mods, RunOutput, RunSpec, Window};

/// Most key presses one macro may send.
pub const MAX_KEY_PRESSES: u64 = 200;

const DEFAULT_DATE: &str = "%m/%d/%Y";

/// Most characters in the name of a declared command.
const MAX_RUN_NAME: usize = 64;

/// Commands that run.
const SUPPORTED: &[&str] = &[
    "KEYS",
    "TAB",
    "SPACE",
    "ENTER",
    "LEFT",
    "RIGHT",
    "UP",
    "DOWN",
    "HOME",
    "END",
    "BACK",
    "DEL",
    "INSERT",
    "SELECTLEFT",
    "SELECTRIGHT",
    "SELECTALL",
    "CUT",
    "COPY",
    "KEY",
    "WAIT",
    "COPYWAIT",
    "RUN",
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
    "CLIPBOARDLOWER",
    "CLIPBOARDCAPWORDS",
    "CLIPBOARDINVERSE",
    "TRIMCLIPBOARD",
    "STAYOPEN",
    "WINDOWSEARCH",
    "WINDOWCONFIG",
    "WINDOWHISTORY",
    "WINDOWCLIPBOARD",
    "WINDOWPERMANENT",
    "WINDOWPASTESEL",
];

/// `ArsClip` commands that are known but do nothing here. Each stays literal as a
/// whole, so that nothing inside its parameters runs.
const UNSUPPORTED: &[&str] = &[
    "MIMIC",
    "CLIPBOARDONLY",
    "DISABLEMONITORING",
    "WAITFORCLIP",
    "PROMPT",
    "PROMPTOPTIONS",
    "PROMPTRESPONSE",
    "PUSHCLIPBOARD",
    "POPFIRST",
    "POPLAST",
    "NEWCLIP",
    "SAVECLIPBOARD",
    "CLIPBOARDFROMFILE",
    "TOTEXTFILE",
    "CLIPBOARDSPLIT",
    "SPLITLOOP",
    "SPLITPIECE",
    "ENDSPLITLOOP",
    "CLEARPOPUP",
    "CLEARREMOVED",
    "MOUSECLICK",
    "RUNCLIP",
    "SHOWPOPUP",
    "SHOWCLIPBOARDTOOLTIP",
    "TOGGLECLIPBOARDBAR",
    "WINDOWREMOVED",
    "WINDOWINSPECT",
    "CLIPMENUTOTEXT",
    "CLIPMENUTOCLIPBOARD",
    "CANCELJAVASCRIPT",
    "INLINECLIP",
    "PINNEDITEM",
];

/// Where something is in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pos {
    /// Byte offset of the `[`.
    pub offset: usize,
    /// From 1.
    pub line: usize,
    /// From 1, in characters.
    pub column: usize,
}

/// Why bracket text stayed literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningKind {
    /// Not a command name.
    Unknown,
    /// A known command that Clipmonger does not run.
    Unsupported,
    /// A command without its closing `]`.
    Unclosed,
    /// A command followed by something that is not one of its parameters.
    Malformed,
}

/// Bracket text that will be pasted as it is.
#[derive(Clone, PartialEq, Eq)]
pub struct Warning {
    pub pos: Pos,
    /// The letters after the `[`, upper-cased; may be empty.
    ///
    /// This is text from the macro source. It is for the editor only and must
    /// never reach a log or an error message.
    pub name: String,
    pub kind: WarningKind,
}

impl fmt::Debug for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Warning")
            .field("pos", &self.pos)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Why a macro is refused before it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    RunHasInsert,
    NeedsClip,
    BadKey,
    TooManyKeys,
    MoveNotToTop,
    BadNumber,
    BadRun,
    RunNameTwice,
}

impl RefusalCode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalCode::RunHasInsert => "run_has_insert",
            RefusalCode::NeedsClip => "needs_clip",
            RefusalCode::BadKey => "bad_key",
            RefusalCode::TooManyKeys => "too_many_keys",
            RefusalCode::MoveNotToTop => "move_not_to_top",
            RefusalCode::BadNumber => "bad_number",
            RefusalCode::BadRun => "bad_run",
            RefusalCode::RunNameTwice => "run_name_twice",
        }
    }
}

/// A problem that is known before running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Problem {
    pub code: RefusalCode,
    pub pos: Pos,
    /// Name of the command concerned.
    pub command: &'static str,
}

/// What a macro needs from whoever runs it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Needs {
    pub keys: bool,
    pub paste: bool,
    pub copy_chord: bool,
    pub clipboard_text: bool,
    pub history: bool,
    pub clicked: bool,
    pub windows: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Transform {
    Upper,
    Lower,
    CapWords,
    Inverse,
    Trim,
}

pub(crate) enum SearchPart {
    Text(String),
    Clipbrd,
    Current,
}

pub(crate) enum Step {
    Text(String),
    Date(String),
    Clipbrd,
    Current,
    /// `None`: the parameter is not a position, so the text is empty.
    PopupItem(Option<ClipRef>),
    Key(Key, Mods, u32),
    SelectAll,
    Cut,
    Copy,
    SelectWordLeft(u32),
    SelectWordRight(u32),
    Wait(u32),
    CopyWait(u32),
    PasteDefault,
    ToClipboard(ClipRef),
    DeleteClip(ClipRef),
    MoveClipTop(ClipRef),
    Find {
        find: String,
        replace: String,
        match_case: bool,
    },
    Transform(Transform),
    Clear,
    StayOpen,
    Window(Window, Option<Vec<SearchPart>>),
    Run(RunSpec),
    /// A web address that takes clip text. The spec holds it as written.
    Open(RunSpec, Vec<SearchPart>),
    /// A command a script may ask for, under its name.
    Declare(String, RunSpec),
}

/// A parsed macro.
pub struct Program {
    pub(crate) steps: Vec<Step>,
    warnings: Vec<Warning>,
    problems: Vec<Problem>,
    key_presses: u64,
    clicked: bool,
}

impl fmt::Debug for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Program")
            .field("steps", &self.steps.len())
            .field("warnings", &self.warnings.len())
            .field("problems", &self.problems)
            .field("key_presses", &self.key_presses)
            .finish_non_exhaustive()
    }
}

impl Program {
    /// Bracket text that stays literal, in source order.
    #[must_use]
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// Everything that can refuse the macro, in source order.
    /// [`RefusalCode::NeedsClip`] applies only without a clicked clip.
    #[must_use]
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// The problem that refuses this run, if any.
    #[must_use]
    pub fn refusal(&self, has_clicked: bool) -> Option<&Problem> {
        self.problems
            .iter()
            .find(|p| !has_clicked || p.code != RefusalCode::NeedsClip)
    }

    /// Where the macro is nothing but declarations and white space, drops the
    /// white space, so that the lines between declarations are not pasted.
    pub fn drop_blank_text(&mut self) {
        let blank = |step: &Step| match step {
            Step::Declare(..) => true,
            Step::Text(text) => text.trim().is_empty(),
            _ => false,
        };
        if self.steps.iter().all(blank) {
            self.steps.retain(|step| matches!(step, Step::Declare(..)));
        }
    }

    /// The command declared under exactly this name.
    #[must_use]
    pub fn declared(&self, name: &str) -> Option<&RunSpec> {
        self.steps.iter().find_map(|step| match step {
            Step::Declare(known, spec) if known == name => Some(spec),
            _ => None,
        })
    }

    /// The programs the macro starts or declares and the web addresses with
    /// clip text it opens, in source order.
    pub fn runs(&self) -> impl Iterator<Item = &RunSpec> {
        self.steps.iter().filter_map(|step| match step {
            Step::Run(spec) | Step::Open(spec, _) | Step::Declare(_, spec) => Some(spec),
            _ => None,
        })
    }

    /// The keys the key commands press, so that all can be checked before the
    /// first one is sent. `mac` as in [`Mods::command`].
    pub fn keys(&self, mac: bool) -> impl Iterator<Item = (Key, Mods)> + '_ {
        let command = Mods::command(false, mac);
        let words = Mods::command(true, mac);
        self.steps.iter().filter_map(move |step| match step {
            Step::Key(key, mods, _) => Some((*key, *mods)),
            Step::SelectAll => Some((Key::Char('A'), command)),
            Step::Cut => Some((Key::Char('X'), command)),
            Step::SelectWordLeft(_) => Some((Key::Left, words)),
            Step::SelectWordRight(_) => Some((Key::Right, words)),
            _ => None,
        })
    }

    /// Whether the macro waits for a copy made by the program it types into.
    #[must_use]
    pub fn waits_for_copy(&self) -> bool {
        self.steps
            .iter()
            .any(|step| matches!(step, Step::CopyWait(_)))
    }

    /// Whether the macro writes the system clipboard other than to paste text.
    #[must_use]
    pub fn writes_clipboard(&self) -> bool {
        self.steps.iter().any(|step| {
            matches!(
                step,
                Step::ToClipboard(_)
                    | Step::Find { .. }
                    | Step::Transform(_)
                    | Step::Clear
                    | Step::CopyWait(_)
                    | Step::Run(RunSpec {
                        output: RunOutput::Clipboard,
                        ..
                    })
            )
        })
    }

    /// Whether the macro reads the clipboard as it was at the start: before
    /// anything of its own has replaced it.
    #[must_use]
    pub fn reads_start_clipboard(&self) -> bool {
        let mut replaced = false;
        for step in &self.steps {
            let current = match step {
                Step::Clipbrd => return true,
                Step::Window(_, Some(parts)) | Step::Open(_, parts) => {
                    if parts.iter().any(|p| matches!(p, SearchPart::Clipbrd)) {
                        return true;
                    }
                    parts.iter().any(|p| matches!(p, SearchPart::Current))
                }
                Step::Current | Step::PasteDefault | Step::Find { .. } | Step::Transform(_) => true,
                Step::Run(spec) => spec.input,
                _ => false,
            };
            if current && !replaced {
                return true;
            }
            replaced |= match step {
                Step::ToClipboard(_) | Step::CopyWait(_) | Step::Clear => true,
                Step::Run(spec) => spec.output == RunOutput::Clipboard,
                _ => false,
            };
        }
        false
    }

    /// Key presses of the whole macro, the copy chord of `[COPYWAIT]` included.
    #[must_use]
    pub fn key_presses(&self) -> u64 {
        self.key_presses
    }

    #[must_use]
    pub fn needs(&self) -> Needs {
        let mut needs = Needs {
            clicked: self.clicked,
            ..Needs::default()
        };
        for step in &self.steps {
            match step {
                Step::Text(_) | Step::Date(_) => needs.paste = true,
                Step::Clipbrd | Step::Current | Step::PasteDefault => {
                    needs.paste = true;
                    needs.clipboard_text = true;
                }
                Step::PopupItem(_) => {
                    needs.paste = true;
                    needs.history = true;
                }
                Step::Key(..)
                | Step::SelectAll
                | Step::Cut
                | Step::SelectWordLeft(_)
                | Step::SelectWordRight(_) => needs.keys = true,
                Step::Copy => {
                    needs.keys = true;
                    needs.copy_chord = true;
                }
                Step::CopyWait(_) => needs.copy_chord = true,
                Step::ToClipboard(_) | Step::DeleteClip(_) | Step::MoveClipTop(_) => {
                    needs.history = true;
                }
                Step::Find { .. } | Step::Transform(_) | Step::Open(..) => {
                    needs.clipboard_text = true;
                }
                Step::Window(_, search) => {
                    needs.windows = true;
                    needs.clipboard_text |= search
                        .iter()
                        .flatten()
                        .any(|part| !matches!(part, SearchPart::Text(_)));
                }
                Step::Run(spec) => {
                    needs.clipboard_text |= spec.input;
                    needs.paste |= spec.output == RunOutput::Paste;
                }
                Step::Wait(_) | Step::Clear | Step::StayOpen | Step::Declare(..) => {}
            }
        }
        needs
    }
}

/// Parses a macro. Never fails: what is not a command is literal text.
#[must_use]
pub fn parse(source: &str) -> Program {
    let mut parser = Parser::new(source);
    parser.scan();
    parser.finish()
}

/// Line and column of increasing offsets.
struct Locator {
    pos: Pos,
}

impl Locator {
    fn at(&mut self, source: &str, offset: usize) -> Pos {
        for c in source[self.pos.offset..offset].chars() {
            if c == '\n' {
                self.pos.line += 1;
                self.pos.column = 1;
            } else {
                self.pos.column += 1;
            }
        }
        self.pos.offset = offset;
        self.pos
    }
}

/// A clip position that can only be read once every `[INDEX]` is known.
struct PendingRef {
    step: usize,
    pos: Pos,
    command: &'static str,
    value: Option<String>,
    /// `TO` of `[MOVECLIP]`.
    to: Option<String>,
}

struct Params {
    value: Option<String>,
    named: Vec<(String, String)>,
}

impl Params {
    fn take(&mut self, name: &str) -> Option<String> {
        let at = self.named.iter().position(|(n, _)| n == name)?;
        Some(self.named.remove(at).1)
    }
}

/// Reads one value and returns it with the text after it.
fn value(text: &str) -> Option<(String, &str)> {
    if let Some(mut rest) = text.strip_prefix('"') {
        let mut out = String::new();
        loop {
            let quote = rest.find('"')?;
            out.push_str(&rest[..quote]);
            rest = &rest[quote + 1..];
            match rest.strip_prefix('"') {
                Some(after) => {
                    out.push('"');
                    rest = after;
                }
                None => return Some((out, rest)),
            }
        }
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    let word = &text[..end];
    (!word.contains('"')).then(|| (word.to_string(), &text[end..]))
}

/// `=value` and ` NAME=value` pairs; `None` for anything else.
fn params(text: &str) -> Option<Params> {
    let mut out = Params {
        value: None,
        named: Vec::new(),
    };
    let mut rest = text;
    if let Some(after) = rest.strip_prefix('=') {
        let (first, after) = value(after)?;
        out.value = Some(first);
        rest = after;
    }
    loop {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            return Some(out);
        }
        if trimmed.len() == rest.len() {
            return None;
        }
        let name_len = letters(trimmed);
        let name = trimmed[..name_len].to_ascii_uppercase();
        let (next, after) = value(trimmed[name_len..].strip_prefix('=')?)?;
        // No command takes more than two, and none takes one twice.
        if name.is_empty() || out.named.len() == 2 || out.named.iter().any(|(n, _)| *n == name) {
            return None;
        }
        out.named.push((name, next));
        rest = after;
    }
}

fn letters(text: &str) -> usize {
    text.bytes().take_while(u8::is_ascii_alphabetic).count()
}

fn is_blank(text: &str) -> bool {
    text.bytes().all(|b| b == b' ' || b == b'\t')
}

/// Length of the spaces, tabs and one line break that start `text`; zero when
/// something else follows on the line.
fn rest_of_line(text: &str) -> usize {
    let blank = text.len() - text.trim_start_matches([' ', '\t']).len();
    let rest = &text[blank..];
    match ["\r\n", "\n"].into_iter().find(|end| rest.starts_with(end)) {
        Some(end) => blank + end.len(),
        None if rest.is_empty() => blank,
        None => 0,
    }
}

/// Offset just past the first `]` outside double quotes.
fn closing(text: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, b) in text.bytes().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            b']' if !quoted => return Some(i + 1),
            _ => {}
        }
    }
    None
}

/// Start and end of the first `[ENDRUN]` or `[/ENDRUN]`.
fn end_of_run(text: &str) -> Option<(usize, usize)> {
    text.match_indices('[').find_map(|(at, _)| {
        ["[ENDRUN]", "[/ENDRUN]"].into_iter().find_map(|tag| {
            let found = text.as_bytes().get(at..at + tag.len())?;
            found
                .eq_ignore_ascii_case(tag.as_bytes())
                .then_some((at, at + tag.len()))
        })
    })
}

fn has_command(text: &str) -> bool {
    text.match_indices('[').any(|(at, _)| {
        let rest = &text[at + 1..];
        let name = &rest[..letters(rest)];
        SUPPORTED.iter().any(|s| s.eq_ignore_ascii_case(name))
    })
}

/// The host, with its port as written, of a web address that takes clip text;
/// `None` for every other command. Scheme, host and port must be fixed text,
/// so that no clip can choose where it is sent.
#[must_use]
pub fn clip_site(command: &str) -> Option<&str> {
    let parts = search_parts(command);
    let mut clips = false;
    for part in &parts {
        match part {
            SearchPart::Text(text) => {
                if has_command(text) || text.contains(|c: char| c.is_whitespace() || c.is_control())
                {
                    return None;
                }
            }
            SearchPart::Clipbrd | SearchPart::Current => clips = true,
        }
    }
    let rest = ["http://", "https://"].into_iter().find_map(|scheme| {
        let head = command.get(..scheme.len())?;
        head.eq_ignore_ascii_case(scheme)
            .then(|| &command[scheme.len()..])
    })?;
    let site = &rest[..rest.find(['/', '?', '#'])?];
    let (host, port) = match site.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (site, None),
    };
    // The longest a host name and a port number get: the question shows both.
    let named = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b));
    let numbered = port.is_none_or(|port| port.len() <= 5 && is_digits(port));
    (clips && named && numbered).then_some(site)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// A number made of digits; too large for the type counts as the largest.
fn number(text: &str) -> Option<u64> {
    is_digits(text).then(|| text.parse().unwrap_or(u64::MAX))
}

/// Missing or not a number: once. Negative: not at all.
fn repeat(text: Option<&str>) -> u64 {
    let Some(text) = text else { return 1 };
    match text.strip_prefix('-') {
        Some(digits) if is_digits(digits) => 0,
        _ => number(text).unwrap_or(1),
    }
}

fn millis(text: Option<&str>, default: u32, min: u32) -> u32 {
    let Some(text) = text else { return default };
    let ms = match text.strip_prefix('-') {
        Some(digits) if is_digits(digits) => 0,
        _ => match number(text) {
            Some(n) => u32::try_from(n).unwrap_or(u32::MAX),
            None => return default,
        },
    };
    ms.clamp(min, 10_000)
}

/// `ACSWHH` and a label: four modifier flags and a Windows key code.
fn key_code(text: &str) -> Option<(Key, Mods)> {
    let head = text.as_bytes().get(..6)?;
    let flag = |i: usize| match head[i] {
        b'0' => Some(false),
        b'1' => Some(true),
        _ => None,
    };
    let mods = Mods {
        alt: flag(0)?,
        ctrl: flag(1)?,
        shift: flag(2)?,
        meta: flag(3)?,
    };
    let digit = |b: u8| char::from(b).to_digit(16);
    let code = u8::try_from(digit(head[4])? * 16 + digit(head[5])?).ok()?;
    let key = match code {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::Left,
        0x26 => Key::Up,
        0x27 => Key::Right,
        0x28 => Key::Down,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30..=0x39 | 0x41..=0x5A => Key::Char(char::from(code)),
        0x70..=0x7B => Key::F(code - 0x6F),
        _ => return None,
    };
    Some((key, mods))
}

fn search_parts(text: &str) -> Vec<SearchPart> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices('[') {
        let found = [
            ("[CLIPBRD]", SearchPart::Clipbrd),
            ("[CLIPBRDCURRENT]", SearchPart::Current),
        ]
        .into_iter()
        .find(|(tag, _)| {
            text.as_bytes()
                .get(at..at + tag.len())
                .is_some_and(|f| f.eq_ignore_ascii_case(tag.as_bytes()))
        });
        if let Some((tag, part)) = found {
            if at > start {
                parts.push(SearchPart::Text(text[start..at].to_string()));
            }
            parts.push(part);
            start = at + tag.len();
        }
    }
    if start < text.len() {
        parts.push(SearchPart::Text(text[start..].to_string()));
    }
    parts
}

/// The escapes of `[CLIPBOARDFIND]`: `\t`, `\n` and `\uXXXX`.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let (c, used) = match rest.as_bytes().get(1) {
            Some(b't') => ('\t', 2),
            Some(b'n') => ('\n', 2),
            Some(b'u') => rest
                .get(2..6)
                .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .and_then(char::from_u32)
                .map_or(('\\', 1), |c| (c, 6)),
            _ => ('\\', 1),
        };
        out.push(c);
        rest = &rest[used..];
    }
    out.push_str(rest);
    out
}

struct Parser<'a> {
    source: &'a str,
    locator: Locator,
    program: Program,
    /// Start of the literal text that has not become a step yet.
    literal: usize,
    ignore_line_breaks: bool,
    /// End of the last declaration that had its line to itself.
    declared_to: usize,
    tokens: Vec<String>,
    pending: Vec<PendingRef>,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Parser {
            source,
            locator: Locator {
                pos: Pos {
                    offset: 0,
                    line: 1,
                    column: 1,
                },
            },
            program: Program {
                steps: Vec::new(),
                warnings: Vec::new(),
                problems: Vec::new(),
                key_presses: 0,
                clicked: false,
            },
            literal: 0,
            ignore_line_breaks: false,
            declared_to: 0,
            tokens: Vec::new(),
            pending: Vec::new(),
        }
    }

    fn scan(&mut self) {
        let source = self.source;
        let mut next = 0;
        while let Some(found) = source[next..].find('[') {
            let at = next + found;
            let pos = self.locator.at(source, at);
            let name_end = at + 1 + letters(&source[at + 1..]);
            let name = source[at + 1..name_end].to_ascii_uppercase();
            let supported = SUPPORTED.iter().copied().find(|s| *s == name);
            if supported.is_none() && !UNSUPPORTED.contains(&name.as_str()) {
                self.warn(pos, name, WarningKind::Unknown);
                next = at + 1;
                continue;
            }
            let Some(len) = closing(&source[name_end..]) else {
                self.warn(pos, name, WarningKind::Unclosed);
                self.refuse_broken_run(pos, supported);
                break;
            };
            next = name_end + len;
            let Some(command) = supported else {
                self.warn(pos, name, WarningKind::Unsupported);
                continue;
            };
            match params(&source[name_end..next - 1]) {
                Some(found) if accepts(command, &found) => {
                    // A declaration takes its own line: the indent goes too.
                    let declares = command == "RUN" && found.named.iter().any(|(n, _)| n == "NAME");
                    match self.blank_before(at).filter(|_| declares) {
                        Some(from) => self.flush_literal(from.max(self.literal)),
                        None => self.flush_literal(at),
                    }
                    if command == "RUN" {
                        next = self.run_command(pos, found, next);
                    } else {
                        self.command(pos, command, found);
                    }
                    self.literal = next;
                }
                _ => {
                    self.warn(pos, name, WarningKind::Malformed);
                    self.refuse_broken_run(pos, supported);
                }
            }
        }
        self.flush_literal(source.len());
    }

    /// A program tag that is not understood refuses the macro: its program
    /// line would otherwise run as ordinary macro commands.
    fn refuse_broken_run(&mut self, pos: Pos, command: Option<&'static str>) {
        if command == Some("RUN") {
            self.refuse(pos, "RUN", RefusalCode::BadRun);
        }
    }

    fn warn(&mut self, pos: Pos, name: String, kind: WarningKind) {
        self.program.warnings.push(Warning { pos, name, kind });
    }

    fn refuse(&mut self, pos: Pos, command: &'static str, code: RefusalCode) {
        self.program.problems.push(Problem { code, pos, command });
    }

    fn flush_literal(&mut self, end: usize) {
        let text = &self.source[self.literal..end];
        self.literal = end;
        let only_breaks = text.bytes().all(|b| b == b'\r' || b == b'\n');
        if !(text.is_empty() || self.ignore_line_breaks && only_breaks) {
            self.program.steps.push(Step::Text(text.to_string()));
        }
    }

    fn step(&mut self, step: Step) {
        self.program.steps.push(step);
    }

    fn presses(&mut self, pos: Pos, command: &'static str, count: u64) {
        let before = self.program.key_presses;
        self.program.key_presses = before.saturating_add(count);
        if before <= MAX_KEY_PRESSES && self.program.key_presses > MAX_KEY_PRESSES {
            self.refuse(pos, command, RefusalCode::TooManyKeys);
        }
    }

    /// A step that presses `count` keys; nothing for zero.
    fn keys(
        &mut self,
        pos: Pos,
        command: &'static str,
        count: u64,
        step: impl FnOnce(u32) -> Step,
    ) {
        self.presses(pos, command, count);
        if count > 0 {
            // A larger count never runs: it is refused above.
            self.step(step(u32::try_from(count).unwrap_or(u32::MAX)));
        }
    }

    fn clip_ref(
        &mut self,
        pos: Pos,
        command: &'static str,
        value: Option<String>,
        to: Option<String>,
        step: Step,
    ) {
        self.pending.push(PendingRef {
            step: self.program.steps.len(),
            pos,
            command,
            value,
            to,
        });
        self.step(step);
    }

    fn command(&mut self, pos: Pos, command: &'static str, mut found: Params) {
        let value = found.value.take();
        // The value of KEY names the key.
        let times = found
            .take("REPEAT")
            .or_else(|| value.clone().filter(|_| command != "KEY"));
        let times = repeat(times.as_deref());
        let none = Mods::default();
        let key = match command {
            "TAB" => Some(Key::Tab),
            "SPACE" => Some(Key::Space),
            "ENTER" => Some(Key::Enter),
            "LEFT" => Some(Key::Left),
            "RIGHT" => Some(Key::Right),
            "UP" => Some(Key::Up),
            "DOWN" => Some(Key::Down),
            "HOME" => Some(Key::Home),
            "END" => Some(Key::End),
            "BACK" => Some(Key::Backspace),
            "DEL" => Some(Key::Delete),
            _ => None,
        };
        if let Some(key) = key {
            self.keys(pos, command, times, |n| Step::Key(key, none, n));
            return;
        }
        match command {
            "KEYS" => {
                if pos.offset == 0 && value.is_some_and(|v| v.eq_ignore_ascii_case("IGNORENL")) {
                    self.ignore_line_breaks = true;
                }
            }
            "INSERT" => self.keys(pos, command, 1, |_| Step::Key(Key::Insert, none, 1)),
            "SELECTALL" => self.keys(pos, command, 1, |_| Step::SelectAll),
            "CUT" => self.keys(pos, command, 1, |_| Step::Cut),
            "COPY" => self.keys(pos, command, 1, |_| Step::Copy),
            "SELECTLEFT" => self.keys(pos, command, times, Step::SelectWordLeft),
            "SELECTRIGHT" => self.keys(pos, command, times, Step::SelectWordRight),
            "KEY" => match value.as_deref().and_then(key_code) {
                Some((key, mods)) => {
                    self.keys(pos, command, times, |n| Step::Key(key, mods, n));
                }
                None => self.refuse(pos, command, RefusalCode::BadKey),
            },
            "WAIT" => self.step(Step::Wait(millis(value.as_deref(), 100, 0))),
            "COPYWAIT" => {
                self.presses(pos, command, 1);
                self.step(Step::CopyWait(millis(value.as_deref(), 1000, 100)));
            }
            "DATE" => {
                let format = value.filter(|v| !v.is_empty());
                self.step(Step::Date(format.unwrap_or_else(|| DEFAULT_DATE.into())));
            }
            "CLIPBRD" => self.step(Step::Clipbrd),
            "CLIPBRDCURRENT" => self.step(Step::Current),
            "POPUPITEM" => {
                self.clip_ref(pos, command, value, None, Step::PopupItem(None));
            }
            "INDEX" => {
                self.program.clicked = true;
                self.refuse(pos, command, RefusalCode::NeedsClip);
                self.tokens
                    .extend(value.filter(|v| !v.is_empty()).map(|v| v.to_lowercase()));
            }
            "TOCLIPBOARD" => {
                let step = Step::ToClipboard(ClipRef::Clicked);
                self.clip_ref(pos, command, value, None, step);
            }
            "DELETECLIP" => {
                let step = Step::DeleteClip(ClipRef::Clicked);
                self.clip_ref(pos, command, value, None, step);
            }
            "MOVECLIP" => {
                let step = Step::MoveClipTop(ClipRef::Clicked);
                self.clip_ref(pos, command, value, found.take("TO"), step);
            }
            "PASTEDEFAULT" => self.step(Step::PasteDefault),
            "CLEAR" => self.step(Step::Clear),
            "STAYOPEN" => self.step(Step::StayOpen),
            "CLIPBOARDFIND" | "CLIPBOARDFINDCASE" => self.step(Step::Find {
                find: unescape(&value.unwrap_or_default()),
                replace: unescape(&found.take("REPLACE").unwrap_or_default()),
                match_case: command == "CLIPBOARDFINDCASE",
            }),
            "CLIPBOARDUPPER" => self.step(Step::Transform(Transform::Upper)),
            "CLIPBOARDLOWER" => self.step(Step::Transform(Transform::Lower)),
            "CLIPBOARDCAPWORDS" => self.step(Step::Transform(Transform::CapWords)),
            "CLIPBOARDINVERSE" => self.step(Step::Transform(Transform::Inverse)),
            "TRIMCLIPBOARD" => self.step(Step::Transform(Transform::Trim)),
            "WINDOWSEARCH" => {
                let parts = value.map(|v| search_parts(&v));
                self.step(Step::Window(Window::Search, parts));
            }
            "WINDOWCONFIG" => self.step(Step::Window(Window::Config, None)),
            "WINDOWHISTORY" => self.step(Step::Window(Window::History, None)),
            "WINDOWCLIPBOARD" => self.step(Step::Window(Window::Clipboard, None)),
            "WINDOWPERMANENT" => self.step(Step::Window(Window::Permanent, None)),
            "WINDOWPASTESEL" => self.step(Step::Window(Window::PasteSelected, None)),
            _ => {}
        }
    }

    /// Takes the command of `[RUN]` from the source and returns the offset
    /// after its end tag.
    /// Where the blanks before `at` begin, if its line holds nothing but them
    /// and declarations so far.
    fn blank_before(&self, at: usize) -> Option<usize> {
        let line = self.source[..at].rfind('\n').map_or(0, |i| i + 1);
        let from = line.max(self.declared_to);
        is_blank(&self.source[from..at]).then_some(from)
    }

    fn run_command(&mut self, pos: Pos, mut found: Params, start: usize) -> usize {
        let rest = &self.source[start..];
        let (end, after) = end_of_run(rest).unwrap_or((rest.len(), rest.len()));
        let command = rest[..end].trim();
        if let Some(name) = found.take("NAME") {
            self.declare(pos, name, command, found);
            // After other text, the break ends that text's line and stays.
            if self.blank_before(pos.offset).is_none() {
                return start + after;
            }
            self.declared_to = start + after;
            return start + after + rest_of_line(&self.source[start + after..]);
        }
        let input = found.take("INPUT");
        let output = found.take("OUTPUT");
        let output = match output {
            None => Some(RunOutput::None),
            Some(v) if v.eq_ignore_ascii_case("PASTE") => Some(RunOutput::Paste),
            Some(v) if v.eq_ignore_ascii_case("CLIPBOARD") => Some(RunOutput::Clipboard),
            Some(_) => None,
        };
        let input_ok = input
            .as_deref()
            .is_none_or(|v| v.eq_ignore_ascii_case("CLIPBOARD"));
        if has_command(command) {
            let plain = input.is_none()
                && matches!(output, Some(RunOutput::None))
                && found.value.is_none()
                && found.named.is_empty();
            if plain && clip_site(command).is_some() {
                let spec = RunSpec {
                    command: command.to_string(),
                    input: false,
                    output: RunOutput::None,
                    declared: false,
                };
                self.step(Step::Open(spec, search_parts(command)));
            } else {
                self.refuse(pos, "RUN", RefusalCode::RunHasInsert);
            }
        } else if let (Some(output), true, true, None, true) = (
            output,
            input_ok,
            !command.is_empty(),
            found.value,
            found.named.is_empty(),
        ) {
            self.step(Step::Run(RunSpec {
                command: command.to_string(),
                input: input.is_some(),
                output,
                declared: false,
            }));
        } else {
            self.refuse(pos, "RUN", RefusalCode::BadRun);
        }
        start + after
    }

    /// `[RUN NAME="x"]`: the command is kept for the script and never runs
    /// where it stands.
    fn declare(&mut self, pos: Pos, name: String, command: &str, mut found: Params) {
        if has_command(command) {
            return self.refuse(pos, "RUN", RefusalCode::RunHasInsert);
        }
        let output = match found.take("OUTPUT") {
            None => Some(RunOutput::None),
            Some(v) if v.eq_ignore_ascii_case("SCRIPT") => Some(RunOutput::Script),
            Some(_) => None,
        };
        let named = !name.is_empty()
            && name.chars().count() <= MAX_RUN_NAME
            && !name.chars().any(char::is_control);
        match output {
            Some(output)
                if named
                    && !command.is_empty()
                    && found.value.is_none()
                    && found.named.is_empty() =>
            {
                if self.program.declared(&name).is_some() {
                    return self.refuse(pos, "RUN", RefusalCode::RunNameTwice);
                }
                let spec = RunSpec {
                    command: command.to_string(),
                    input: false,
                    output,
                    declared: true,
                };
                self.step(Step::Declare(name, spec));
            }
            _ => self.refuse(pos, "RUN", RefusalCode::BadRun),
        }
    }

    fn finish(mut self) -> Program {
        for pending in std::mem::take(&mut self.pending) {
            self.resolve(&pending);
        }
        self.program.problems.sort_by_key(|p| p.pos.offset);
        self.program
    }

    fn resolve(&mut self, pending: &PendingRef) {
        let tokens = &self.tokens;
        let read = |text: &str| {
            if tokens.contains(&text.to_lowercase()) {
                Some(ClipRef::Clicked)
            } else {
                number(text).map(|n| ClipRef::Index(usize::try_from(n).unwrap_or(usize::MAX)))
            }
        };
        let clip = pending.value.as_deref().and_then(read);
        let to = pending.to.as_deref().map(read);
        let step = &mut self.program.steps[pending.step];
        if let Step::PopupItem(slot) = step {
            *slot = clip;
            return;
        }
        let code = match (clip, to) {
            (None, _) | (_, Some(None)) => Some(RefusalCode::BadNumber),
            (Some(clip), to) => {
                if let Step::ToClipboard(slot) | Step::DeleteClip(slot) | Step::MoveClipTop(slot) =
                    step
                {
                    *slot = clip;
                }
                let to_top = to == Some(Some(ClipRef::Index(0)));
                (pending.command == "MOVECLIP" && !to_top).then_some(RefusalCode::MoveNotToTop)
            }
        };
        if let Some(code) = code {
            self.refuse(pending.pos, pending.command, code);
        }
    }
}

/// Whether a command takes these parameters.
fn accepts(command: &str, found: &Params) -> bool {
    let value = found.value.is_some();
    let only = |names: &[&str]| found.named.iter().all(|(n, _)| names.contains(&n.as_str()));
    match command {
        "TAB" | "SPACE" | "ENTER" | "LEFT" | "RIGHT" | "UP" | "DOWN" | "HOME" | "END" | "BACK"
        | "DEL" | "SELECTLEFT" | "SELECTRIGHT" | "KEY" => only(&["REPEAT"]),
        // These run once. A count is ignored; other values are ArsClip
        // variants such as [COPY="APPEND"].
        "INSERT" | "SELECTALL" | "CUT" | "COPY" => {
            only(&["REPEAT"]) && found.value.as_deref().is_none_or(is_digits)
        }
        "KEYS" | "WAIT" | "COPYWAIT" | "DATE" | "POPUPITEM" | "INDEX" | "TOCLIPBOARD"
        | "DELETECLIP" | "WINDOWSEARCH" => only(&[]),
        "MOVECLIP" => only(&["TO"]),
        "CLIPBOARDFIND" | "CLIPBOARDFINDCASE" => only(&["REPLACE"]),
        // Anything on RUN is judged there, where it refuses the macro.
        "RUN" => true,
        _ => !value && only(&[]),
    }
}
