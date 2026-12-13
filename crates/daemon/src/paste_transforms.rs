//! Resolve paste actions before choosing any backend or per-program method.
use std::borrow::Cow;

use clipmonger_core::{plain_text::plain_text, text_transform::TextTransform};

use super::{IpcError, Value};

type Payloads = [(String, Vec<u8>)];

pub(super) fn transform_payloads<'a>(
    payloads: &'a Payloads,
    params: &Value,
) -> Result<Cow<'a, Payloads>, IpcError> {
    let Some(name) = params.get("transform") else {
        return Ok(Cow::Borrowed(payloads));
    };
    let transform = name
        .as_str()
        .and_then(TextTransform::parse)
        .ok_or_else(|| IpcError::new("bad_params", "unknown transform".into()))?;
    let text = plain_text(payloads)
        .ok_or_else(|| IpcError::new("invalid", "no text to transform".into()))?;
    let transformed = transform.apply(&text);
    if transformed.is_empty() {
        return Err(IpcError::new(
            "invalid",
            "nothing to paste after the transform".into(),
        ));
    }
    Ok(Cow::Owned(vec![(
        "text/plain;charset=utf-8".into(),
        transformed.into_bytes(),
    )]))
}

#[cfg(any(all(windows, feature = "backend-windows"), test))]
pub(super) fn helper_text(payloads: &Payloads) -> Result<String, IpcError> {
    let bytes = payloads
        .iter()
        .find(|(mime, _)| mime.split(';').next() == Some("text/plain"))
        .map_or(&[][..], |(_, bytes)| bytes.as_slice());
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        IpcError::new(
            "backend",
            "paste.execute: helper route needs UTF-8 text".into(),
        )
    })
}
