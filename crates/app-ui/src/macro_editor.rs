//! What the permanent editor knows about macros: the commands it offers, the
//! check of the source and the words for a test run. No drawing here.

use clipmonger_ipc::proto::IpcError;
use clipmonger_macrolib::{parse, RefusalCode, WarningKind};
use serde_json::Value;

use crate::ipc_bridge::UiCmd;
use crate::{macro_text, strings};

/// Most characters of one text shown in the test view.
const SHOWN_CHARS: usize = 2000;

/// The insert menu: each section's name, then its commands as the text
/// inserted and what it does.
pub const INSERTS: &[(&str, &[(&str, &str)])] = &[
    (
        "macro.section_keys",
        &[
            ("[TAB]", "macro.cmd_tab"),
            ("[ENTER]", "macro.cmd_enter"),
            ("[SPACE]", "macro.cmd_space"),
            ("[TAB=3]", "macro.cmd_repeat"),
            ("[LEFT]", "macro.cmd_left"),
            ("[RIGHT]", "macro.cmd_right"),
            ("[UP]", "macro.cmd_up"),
            ("[DOWN]", "macro.cmd_down"),
            ("[HOME]", "macro.cmd_home"),
            ("[END]", "macro.cmd_end"),
            ("[BACK]", "macro.cmd_back"),
            ("[DEL]", "macro.cmd_del"),
            ("[INSERT]", "macro.cmd_insert"),
            ("[SELECTLEFT]", "macro.cmd_selectleft"),
            ("[SELECTRIGHT]", "macro.cmd_selectright"),
            ("[SELECTALL]", "macro.cmd_selectall"),
            ("[CUT]", "macro.cmd_cut"),
            ("[COPY]", "macro.cmd_copy"),
            ("[KEY=\"010056CTRL+V\"]", "macro.cmd_key"),
            ("[WAIT=500]", "macro.cmd_wait"),
        ],
    ),
    (
        "macro.section_text",
        &[
            ("[DATE]", "macro.cmd_date"),
            ("[DATE=\"%H:%M\"]", "macro.cmd_time"),
            ("[CLIPBRD]", "macro.cmd_clipbrd"),
            ("[CLIPBRDCURRENT]", "macro.cmd_clipbrdcurrent"),
            ("[PASTEDEFAULT]", "macro.cmd_pastedefault"),
            ("[POPUPITEM=0]", "macro.cmd_popupitem"),
            ("[KEYS]", "macro.cmd_keys"),
            ("[KEYS=\"IGNORENL\"]", "macro.cmd_ignorenl"),
        ],
    ),
    (
        "macro.section_clipboard",
        &[
            ("[COPYWAIT]", "macro.cmd_copywait"),
            ("[TOCLIPBOARD=0]", "macro.cmd_toclipboard"),
            ("[CLEAR]", "macro.cmd_clear"),
            ("[CLIPBOARDUPPER]", "macro.cmd_upper"),
            ("[CLIPBOARDLOWER]", "macro.cmd_lower"),
            ("[CLIPBOARDCAPWORDS]", "macro.cmd_capwords"),
            ("[CLIPBOARDINVERSE]", "macro.cmd_inverse"),
            ("[TRIMCLIPBOARD]", "macro.cmd_trim"),
            ("[CLIPBOARDFIND=\"\\t\" REPLACE=\" \"]", "macro.cmd_find"),
            (
                "[CLIPBOARDFINDCASE=\"A\" REPLACE=\"a\"]",
                "macro.cmd_findcase",
            ),
            ("[DELETECLIP=0]", "macro.cmd_deleteclip"),
            ("[MOVECLIP=1 TO=0]", "macro.cmd_moveclip"),
            ("[INDEX=$i]", "macro.cmd_index"),
        ],
    ),
    (
        "macro.section_windows",
        &[
            ("[STAYOPEN]", "macro.cmd_stayopen"),
            ("[WINDOWSEARCH]", "macro.cmd_windowsearch"),
            ("[WINDOWCONFIG]", "macro.cmd_windowconfig"),
            ("[WINDOWHISTORY]", "macro.cmd_windowhistory"),
            ("[WINDOWCLIPBOARD]", "macro.cmd_windowclipboard"),
            ("[WINDOWPERMANENT]", "macro.cmd_windowpermanent"),
            ("[WINDOWPASTESEL]", "macro.cmd_windowpastesel"),
        ],
    ),
    (
        "macro.section_programs",
        &[
            ("[RUN]https://example.org[ENDRUN]", "macro.cmd_run"),
            ("[RUN OUTPUT=PASTE]hostname[ENDRUN]", "macro.cmd_run_paste"),
            (
                "[RUN INPUT=CLIPBOARD OUTPUT=CLIPBOARD]sort[ENDRUN]",
                "macro.cmd_run_filter",
            ),
            (
                "[RUN NAME=\"name\"]command[ENDRUN]",
                "macro.cmd_run_declare",
            ),
            (
                "[RUN NAME=\"name\" OUTPUT=SCRIPT]command[ENDRUN]",
                "macro.cmd_run_declare_output",
            ),
        ],
    ),
];

/// Example macros as name and source.
pub const EXAMPLES: &[(&str, &str)] = &[
    ("macro.example_closing", "macro.example_closing_body"),
    ("macro.example_form", "macro.example_form_body"),
    ("macro.example_quote", "macro.example_quote_body"),
    ("macro.example_capitals", "macro.example_capitals_body"),
];

/// The calls a script can make: the text inserted and what it does.
pub const SCRIPT_INSERTS: &[(&str, &str)] = &[
    ("getPopupClip(0)", "macro.js_get_clip"),
    ("getClipboard()", "macro.js_get_clipboard"),
    ("setClipboard(\"text\")", "macro.js_set_clipboard"),
    ("deletePopupClip(0)", "macro.js_delete"),
    ("run(\"name\", \"input\")", "macro.js_run"),
    ("alert(\"message\")", "macro.js_alert"),
    ("paste(\"text\")", "macro.js_paste"),
];

/// Example scripts as name and source.
pub const SCRIPT_EXAMPLES: &[(&str, &str)] = &[
    (
        "macro.script_example_upper",
        "macro.script_example_upper_body",
    ),
    ("macro.script_example_ask", "macro.script_example_ask_body"),
    (
        "macro.script_example_sort",
        "macro.script_example_sort_body",
    ),
];

/// Put `text` into `body` at `selection` (character positions, replaced), or
/// at the end. Returns the character position after it.
pub fn insert_at(body: &mut String, selection: Option<(usize, usize)>, text: &str) -> usize {
    let byte = |body: &str, at: usize| body.char_indices().nth(at).map_or(body.len(), |(i, _)| i);
    let end = body.chars().count();
    let (a, b) = selection.unwrap_or((end, end));
    let (from, to) = (a.min(b).min(end), a.max(b).min(end));
    let range = byte(body, from)..byte(body, to);
    body.replace_range(range, text);
    from + text.chars().count()
}

/// One line of the check list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckLine {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl CheckLine {
    /// The line with its position.
    #[must_use]
    pub fn text(&self) -> String {
        strings::text("macro.check_line")
            .replace("{line}", &self.line.to_string())
            .replace("{column}", &self.column.to_string())
            .replace("{message}", &self.message)
    }
}

/// Everything the parser has to say about `source`, in source order.
#[must_use]
pub fn check(source: &str) -> Vec<CheckLine> {
    let program = parse(source);
    let warnings = program.warnings().iter().map(|warning| {
        let id = match warning.kind {
            WarningKind::Unknown if warning.name.is_empty() => "macro.warn_bracket",
            WarningKind::Unknown => "macro.warn_unknown",
            WarningKind::Unsupported => "macro.warn_unsupported",
            WarningKind::Unclosed => "macro.warn_unclosed",
            WarningKind::Malformed => "macro.warn_malformed",
        };
        CheckLine {
            line: warning.pos.line,
            column: warning.pos.column,
            message: strings::text(id).replace("{name}", &warning.name),
        }
    });
    let problems = program.problems().iter().map(|problem| {
        // A clip-menu macro is not wrong, it only has one place to run from.
        let id = if problem.code == RefusalCode::NeedsClip {
            "macro.check_note"
        } else {
            "macro.check_refused"
        };
        CheckLine {
            line: problem.pos.line,
            column: problem.pos.column,
            message: strings::text(id)
                .replace("{command}", problem.command)
                .replace("{reason}", macro_text::reason(problem.code.as_str())),
        }
    });
    let mut lines: Vec<CheckLine> = warnings.chain(problems).collect();
    lines.sort_by_key(|line| (line.line, line.column));
    lines
}

/// Whether the macro has a `[RUN]`.
#[must_use]
pub fn starts_programs(source: &str) -> bool {
    parse(source).runs().next().is_some()
}

/// Whether `source` declares a command, which only a script can start.
#[must_use]
pub fn declares_commands(source: &str) -> bool {
    parse(source).runs().any(|run| run.declared)
}

/// The words for one `macro.test` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestView {
    /// Why it would not run, or where it would stop.
    pub outcome: Option<String>,
    /// The text that would be pasted.
    pub text: String,
    pub steps: Vec<String>,
    /// A program's output belongs in the text and is not there.
    pub output_missing: bool,
    /// The script reads a command's output, which a test leaves empty.
    pub script_output_missing: bool,
    /// The macro works on a clicked clip, and the newest one stood in.
    pub newest_clip: bool,
}

fn shown(text: &str) -> String {
    match text.char_indices().nth(SHOWN_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// [`shown`] with hidden and text-direction characters written out, as in
/// the question before a program starts.
fn shown_line(text: &str) -> String {
    macro_text::visible(&shown(text))
}

/// [`shown_line`] for text of several lines.
fn shown_lines(text: &str) -> String {
    macro_text::visible_lines(&shown(text))
}

impl TestView {
    #[must_use]
    pub fn from_reply(reply: &Value) -> Self {
        let because = |key: &str, id: &str| {
            reply[key]["code"].as_str().map(|code| {
                macro_text::placed(
                    &strings::text(id).replace("{reason}", macro_text::reason(code)),
                    reply[key]["line"].as_u64(),
                    reply[key]["column"].as_u64(),
                )
            })
        };
        Self {
            outcome: because("refused", "macro.test_refused")
                .or_else(|| because("stopped", "macro.test_stopped")),
            text: shown_lines(reply["text"].as_str().unwrap_or_default()),
            output_missing: reply["actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|a| a["output"] == "paste")),
            script_output_missing: reply["actions"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|a| a["output"] == "script")),
            newest_clip: reply["newest_clip"] == true,
            steps: reply["actions"]
                .as_array()
                .map(|actions| actions.iter().map(step).collect())
                .unwrap_or_default(),
        }
    }
}

/// One step of a test run in words.
#[must_use]
pub fn step(action: &Value) -> String {
    let field = |key: &str| action[key].as_str().unwrap_or_default();
    let number = |key: &str| action[key].as_u64().unwrap_or(0);
    let say = |id: &str| strings::text(id).to_string();
    let with_text = |id: &str| say(id).replace("{text}", &shown_lines(field("text")));
    let clip = |id: &str, clicked: &str| match action["clip"].as_u64() {
        Some(n) => say(id).replace("{n}", &n.to_string()),
        None => say(clicked),
    };
    match field("action") {
        "paste" => with_text("macro.step_paste"),
        "alert" => with_text("macro.step_alert"),
        "key" => {
            let mut keys: Vec<String> = action["mods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|held| say(&format!("macro.mod_{held}")))
                .collect();
            keys.push(field("key").to_string());
            strings::counted("macro.step_key", number("repeat")).replace("{key}", &keys.join("+"))
        }
        "select_all" => say("macro.step_select_all"),
        "cut" => say("macro.step_cut"),
        "copy" => say("macro.step_copy"),
        "select_word_left" => strings::counted("macro.step_words_left", number("repeat")),
        "select_word_right" => strings::counted("macro.step_words_right", number("repeat")),
        "wait" => say("macro.step_wait").replace("{ms}", &number("ms").to_string()),
        "copy_wait" => say("macro.step_copy_wait").replace("{ms}", &number("ms").to_string()),
        "paste_clipboard" => say("macro.step_paste_clipboard"),
        "to_clipboard" => clip("macro.step_to_clipboard", "macro.step_to_clipboard_clicked"),
        "set_clipboard" => with_text("macro.step_set_clipboard"),
        "clear_clipboard" => say("macro.step_clear"),
        "delete_clip" => clip("macro.step_delete", "macro.step_delete_clicked"),
        "move_clip_top" => clip("macro.step_move", "macro.step_move_clicked"),
        "window" => {
            let window = say(&format!(
                "macro.window_{}",
                field("window").to_ascii_lowercase()
            ));
            match action["search"].as_str() {
                Some(search) => say("macro.step_window_search")
                    .replace("{window}", &window)
                    .replace("{text}", &shown_line(search)),
                None => say("macro.step_window").replace("{window}", &window),
            }
        }
        "stay_open" => say("macro.step_stay_open"),
        "open" => say("macro.step_open")
            .replace("{host}", &shown_line(field("site")))
            .replace("{command}", &shown_line(field("command"))),
        "run" => {
            let declared = action["declared"] == true;
            let (run, input) = if declared {
                ("macro.step_run_declared", "macro.step_run_script_input")
            } else {
                ("macro.step_run", "macro.step_run_input")
            };
            let mut parts = vec![say(run).replace("{command}", &shown_line(field("command")))];
            if action["shell"] == true {
                parts.push(say("macro.step_run_shell"));
            }
            if action["input"] == true {
                parts.push(say(input));
            }
            match field("output") {
                "paste" => parts.push(say("macro.step_run_paste")),
                "clipboard" => parts.push(say("macro.step_run_clipboard")),
                "script" => parts.push(say("macro.step_run_script_output")),
                _ => {}
            }
            parts.join("; ")
        }
        other => other.to_string(),
    }
}

/// The editor's state besides the draft.
#[derive(Debug, Default)]
pub struct EditorState {
    /// The "hotkey only" tick of the new-group row.
    pub new_group_hidden: bool,
    tag: u64,
    /// Source, script and shell tick of the newest test.
    tested: Option<(String, String, bool)>,
    result: Option<Result<TestView, String>>,
}

impl EditorState {
    /// Ask what `body` and the script `js` would do. A blank script is none.
    pub fn test(&mut self, body: &str, js: &str, run_in_shell: bool) -> UiCmd {
        self.tag += 1;
        self.tested = Some((body.to_string(), js.to_string(), run_in_shell));
        self.result = None;
        UiCmd::MacroTest {
            tag: self.tag,
            body: body.to_string(),
            js: (!js.trim().is_empty()).then(|| js.to_string()),
            run_in_shell,
        }
    }

    /// Take a reply; one for an older test is dropped.
    pub fn tested(&mut self, tag: u64, outcome: Result<Value, IpcError>) {
        if tag != self.tag {
            return;
        }
        self.result = Some(match outcome {
            Ok(reply) => Ok(TestView::from_reply(&reply)),
            Err(error) => Err(strings::text("macro.test_failed")
                .replace("{reason}", macro_text::reason(&error.code))),
        });
    }

    /// Whether the test of this source has not been answered yet.
    #[must_use]
    pub fn testing(&self, body: &str, js: &str, run_in_shell: bool) -> bool {
        self.result.is_none() && self.tested_is(body, js, run_in_shell)
    }

    /// The result, while the source is still what was tested.
    #[must_use]
    pub fn result_for(
        &self,
        body: &str,
        js: &str,
        run_in_shell: bool,
    ) -> Option<&Result<TestView, String>> {
        self.tested_is(body, js, run_in_shell)
            .then_some(self.result.as_ref())
            .flatten()
    }

    fn tested_is(&self, body: &str, js: &str, run_in_shell: bool) -> bool {
        self.tested.as_ref().is_some_and(|(tested, script, shell)| {
            tested == body && script == js && *shell == run_in_shell
        })
    }
}
