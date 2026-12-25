//! A plugin's own texts.

use std::collections::HashMap;
use std::path::Path;

use super::{folder, plain, Package};

const MAX_CHARS: usize = 80;

/// The plugin's texts in the languages of `tags`, the most wanted first. Only
/// keys under the plugin's own id count, so that it renames nothing else.
#[must_use]
pub fn messages(folder: &Path, package: &Package, tags: &[&str]) -> HashMap<String, String> {
    let own = format!("{}.", package.manifest.id);
    let mut found = HashMap::new();
    for tag in tags {
        let listed = package.manifest.locales.iter();
        for locale in listed.filter(|locale| locale.eq_ignore_ascii_case(tag)) {
            let file = folder.join("locales").join(format!("{locale}.toml"));
            let Some(table) = folder::read(&file, folder::MAX_LOCALE)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| toml::from_str::<toml::Table>(&text).ok())
            else {
                continue;
            };
            let Some(messages) = table.get("messages").and_then(toml::Value::as_table) else {
                continue;
            };
            for (key, value) in messages {
                if !key.starts_with(&own) {
                    continue;
                }
                let text = value.as_str().map(|text| plain(text, MAX_CHARS));
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    found.entry(key.clone()).or_insert(text);
                }
            }
        }
    }
    found
}
