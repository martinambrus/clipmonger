//! "Count words": a sample Clipmonger plugin. It adds that item to the menu of
//! a clip; chosen, it adds a new clip with the number of words.
//!
//! The daemon starts the program and speaks with it over stdin and stdout, one
//! JSON object per line, so any language will do. A request has `"kind":"req"`
//! and an `id`; its answer has `"kind":"res"`, the same `id` and either a
//! `result` or an `error`. Events (`"kind":"event"`) need no answer, and unknown
//! ones are to be ignored.
//!
//! Rules to keep: stdout is for the protocol only; print diagnostics to stderr
//! (they go to `logs/plugin-wordcount.log` in the profile) and never what a
//! clip holds; write nothing into the plugin's own folder, since a changed file
//! turns the plugin off.

use std::collections::VecDeque;
use std::io::{self, BufRead as _, Write as _};

use serde_json::{json, Value};

/// The daemon at the other end of stdin and stdout.
#[derive(Default)]
struct Daemon {
    sent: u64,
    /// Menu choices that arrived while an answer was awaited.
    chosen: VecDeque<Value>,
}

impl Daemon {
    /// The next frame, or `None` when the daemon has closed the input.
    fn read() -> Option<Value> {
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line).ok()? == 0 {
            return None;
        }
        // A line that is not JSON reads as null, which nothing answers to.
        Some(serde_json::from_str(&line).unwrap_or_default())
    }

    fn send(frame: &Value) -> Option<()> {
        let mut out = io::stdout().lock();
        writeln!(out, "{frame}").ok()?;
        out.flush().ok()
    }

    /// Make a request and wait for its result. `None`: the daemon refused it,
    /// or is gone; either way there is nothing left to do for it.
    fn call(&mut self, method: &str, params: &Value) -> Option<Value> {
        self.sent += 1;
        let id = format!("p{}", self.sent);
        Self::send(&json!({"v": "ipc/v1", "id": id, "kind": "req",
                           "method": method, "params": params}))?;
        loop {
            let mut frame = Self::read()?;
            if frame["kind"] == "res" && frame["id"] == id.as_str() {
                if let Some(code) = frame["error"]["code"].as_str() {
                    eprintln!("{method} was refused: {code}");
                    return None;
                }
                return Some(frame["result"].take());
            }
            if is_invocation(&frame) {
                self.chosen.push_back(frame);
            }
        }
    }

    /// Wait until the user chooses a menu item.
    fn next_invocation(&mut self) -> Option<Value> {
        if let Some(frame) = self.chosen.pop_front() {
            return Some(frame);
        }
        loop {
            let frame = Self::read()?;
            if is_invocation(&frame) {
                return Some(frame);
            }
        }
    }

    fn count_clip(&mut self, id: &Value) -> Option<()> {
        let found = self.call("history.get", &json!({"id": id}))?;
        let clip = &found["clip"];
        // A very long text arrives cut short; a count of a part would be wrong.
        if clip["text_cut"] == true {
            eprintln!("the clip is too long to count");
            return None;
        }
        // A picture, for one, has no text.
        let words = count_words(clip["text"].as_str()?);
        self.call("history.add", &json!({"text": words.to_string()}))?;
        Some(())
    }
}

fn is_invocation(frame: &Value) -> bool {
    frame["kind"] == "req" && frame["method"] == "ui.invoke"
}

/// Words are what whitespace separates.
fn count_words(text: &str) -> usize {
    text.split_whitespace().count()
}

fn main() {
    let mut daemon = Daemon::default();
    // Hello comes first: it names the protocol versions the program speaks.
    if daemon.call("hello", &json!({"min": 1, "max": 1})).is_none() {
        return;
    }
    // `label_key` picks the translation "wordcount.count_words" from
    // `locales/`; `label` is what is shown where there is none.
    let items = json!({"items": [{"id": "count", "place": "clip",
                                  "label": "Count words", "label_key": "count_words"}]});
    if daemon.call("ui.contribute", &items).is_none() {
        return;
    }
    while let Some(invocation) = daemon.next_invocation() {
        daemon.count_clip(&invocation["params"]["clip"]);
        // Every invocation must be answered, whatever came of it, or the
        // daemon takes the program for stuck and restarts it.
        let answer = json!({"v": "ipc/v1", "id": invocation["id"],
                            "kind": "res", "result": {}});
        if Daemon::send(&answer).is_none() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::count_words;

    #[test]
    fn words_are_what_whitespace_separates() {
        assert_eq!(count_words(""), 0);
        assert_eq!(count_words(" \t\r\n "), 0);
        assert_eq!(count_words("one"), 1);
        assert_eq!(count_words("  one  two, three. "), 3);
        assert_eq!(count_words("one\ntwo\r\nthree\tfour"), 4);
        assert_eq!(count_words("Žltý kôň\u{a0}úpel"), 3);
        assert_eq!(count_words("Привет мир\u{3000}世界"), 3);
    }
}
