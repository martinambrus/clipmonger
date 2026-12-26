//! Overwriting the copies of a passphrase that travel with an IPC request.

use serde_json::Value;

/// The params that carry a passphrase.
const SECRET_PARAMS: [&str; 3] = ["passphrase", "old", "new"];

/// Overwrite `bytes` with zeros; the compiler may not drop the write.
pub fn wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(bytes);
}

/// Overwrite a string's whole buffer, also what was typed and deleted again,
/// and leave it empty.
pub fn wipe_string(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    // Within the capacity, so the buffer does not move.
    bytes.resize(bytes.capacity(), 0);
    wipe(&mut bytes);
    bytes.clear();
    // Zeros only, so this cannot fail; the allocation is kept for reuse.
    *text = String::from_utf8(bytes).unwrap_or_default();
}

/// Overwrite the passphrases among the params of a request.
pub fn wipe_params(params: &mut Value) {
    for name in SECRET_PARAMS {
        if let Some(Value::String(text)) = params.get_mut(name) {
            wipe_string(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passphrases_are_overwritten_and_other_params_stay() {
        let mut params = serde_json::json!({
            "passphrase": "one", "old": "two", "new": "three", "src": "a.zip"
        });
        wipe_params(&mut params);
        assert_eq!(
            params,
            serde_json::json!({"passphrase": "", "old": "", "new": "", "src": "a.zip"})
        );
        let mut text = String::with_capacity(64);
        text.push_str("secret");
        let at = text.as_ptr();
        wipe_string(&mut text);
        assert!(text.is_empty() && text.capacity() >= 64);
        assert_eq!(text.as_ptr(), at);
    }
}
