use serde::{Deserialize, Serialize};

/// What the driver sends once the host is ready.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub script: String,
    pub memory: usize,
    pub stack: usize,
    pub time_ms: u64,
}

/// A function the script called. Field-less variants have braces so that extra
/// keys are refused.
#[derive(Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Call {
    GetPopupClip { index: u64 },
    GetClipboard {},
    SetClipboard { text: String },
    DeletePopupClip { index: u64 },
    Paste { text: String },
    Run { name: String, input: Option<String> },
    Alert { text: String },
}

/// The answer to a [`Call`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reply {
    pub value: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Class {
    Syntax,
    Reference,
    Type,
    Range,
    Other,
    Memory,
    Stack,
    Time,
    TooLarge,
}

/// Why the script failed. It has no text: a thrown value or an engine message
/// can quote the clipboard.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Failure {
    pub class: Class,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl From<Class> for Failure {
    fn from(class: Class) -> Self {
        Failure {
            class,
            line: None,
            column: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ready {
    pub ready: u8,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Done {
    pub done: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Failed {
    pub error: Failure,
}

/// `message` as one line.
pub(crate) fn line(message: &impl Serialize) -> std::io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    Ok(line)
}
