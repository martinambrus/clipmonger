//! Translations: catalogs, the fallback chain and string lookup.
//!
//! Each string is taken from the chosen language, else from the fallback
//! language, else it is the English in the program. The state is shared by the
//! whole process; before [`init`] everything is English.

mod catalog;
pub mod messages;
mod plural;
mod pseudo;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock};

pub use catalog::{check, template, Report};
use plural::Category;

include!(concat!(env!("OUT_DIR"), "/shipped_locales.rs"));

/// Raised when an id changes its meaning or its placeholders.
pub const ID_SET_VERSION: u32 = 1;
/// The locale setting that follows the operating system.
pub const SYSTEM: &str = "system";
pub const ENGLISH: &str = "en";
/// The pseudo-language of debug builds.
pub const PSEUDO: &str = "en-XA";
pub const MAX_FILE_BYTES: usize = 512 * 1024;
pub const MAX_FILES: usize = 64;
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024;

/// A language that can be selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    pub tag: String,
    /// The language's name in that language.
    pub name: String,
    pub draft: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Catalog {
    tag: String,
    name: Option<String>,
    draft: bool,
    messages: HashMap<String, catalog::Message<&'static str>>,
}

struct State {
    /// Profile catalogs come before shipped ones, so they override them.
    catalogs: Vec<Arc<Catalog>>,
    system: Vec<String>,
    /// The catalogs to search, in order.
    active: Vec<Arc<Catalog>>,
    pseudo: bool,
}

static STATE: RwLock<State> = RwLock::new(State {
    catalogs: Vec::new(),
    system: Vec::new(),
    active: Vec::new(),
    pseudo: false,
});
static GENERATION: AtomicU64 = AtomicU64::new(0);
static INTERNED: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);
static PSEUDO_CACHE: LazyLock<Mutex<HashMap<String, &'static str>>> = LazyLock::new(Mutex::default);
/// Every warning so far, and those not yet taken.
static WARNINGS: LazyLock<Mutex<(HashSet<String>, Vec<String>)>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn warn(message: String) {
    let mut warnings = lock(&WARNINGS);
    if warnings.0.insert(message.clone()) {
        warnings.1.push(message);
    }
}

/// The warnings since the last call; each distinct one is given once.
#[must_use]
pub fn take_warnings() -> Vec<String> {
    std::mem::take(&mut lock(&WARNINGS).1)
}

fn intern(text: String) -> &'static str {
    let mut interned = lock(&INTERNED);
    if let Some(known) = interned.get(text.as_str()) {
        return known;
    }
    let leaked: &'static str = Box::leak(text.into_boxed_str());
    interned.insert(leaked);
    leaked
}

/// Whether `tag` has the shape of a BCP 47 tag such as `sk` or `sr-Latn-RS`.
#[must_use]
pub fn valid_tag(tag: &str) -> bool {
    let mut subtags = tag.split('-');
    let language = subtags.next().unwrap_or_default();
    tag.len() <= 35
        && (2..=3).contains(&language.len())
        && language.bytes().all(|byte| byte.is_ascii_alphabetic())
        && subtags.all(|subtag| {
            (2..=8).contains(&subtag.len())
                && subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

/// The user's languages, most wanted first.
#[must_use]
pub fn system_locales() -> Vec<String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        posix_locales(|name| std::env::var(name).ok())
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        sys_locale::get_locales().collect()
    }
}

/// The languages of a Unix session, read as gettext does. Under the C locale
/// nothing is translated, whatever `LANGUAGE` holds: scripts set it to get
/// English.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn posix_locales(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let set = |name| var(name).filter(|value| !value.is_empty());
    // `sk_SK.UTF-8@euro` is the tag sk-SK.
    let tag = |locale: &str| {
        let name = locale.split(['.', '@']).next().unwrap_or_default();
        name.replace('_', "-")
    };
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(set)
        .map(|locale| tag(&locale))
        .filter(|locale| !matches!(locale.as_str(), "" | "C" | "POSIX"));
    let Some(locale) = locale else {
        return vec![ENGLISH.to_owned()];
    };
    let preferred = set("LANGUAGE").unwrap_or_default();
    preferred
        .split(':')
        .map(tag)
        .filter(|wanted| !wanted.is_empty())
        .chain([locale])
        .collect()
}

fn shipped_usable(draft: bool, debug_build: bool) -> bool {
    debug_build || !draft
}

/// Read one catalog, warning about what cannot be used.
fn read_catalog(file: &str, tag: &str, text: &str) -> Option<Catalog> {
    if !valid_tag(tag) {
        warn(format!("{file}: not named after a language tag; ignored"));
        return None;
    }
    let parsed = match catalog::parse(text) {
        Ok(parsed) => parsed,
        Err(error) => {
            warn(format!("{file}: {error}; ignored"));
            return None;
        }
    };
    let mut messages = HashMap::new();
    for (id, message) in parsed.messages {
        let message = match message {
            Ok(catalog::Message::Text(text)) => catalog::Message::Text(intern(text)),
            Ok(catalog::Message::Plural(forms)) => catalog::Message::Plural(
                forms
                    .into_iter()
                    .map(|(category, text)| (category, intern(text)))
                    .collect(),
            ),
            Err(error) => {
                warn(format!("{file}: {id}: {error}; skipped"));
                continue;
            }
        };
        messages.insert(id, message);
    }
    Some(Catalog {
        tag: tag.to_owned(),
        name: parsed.name,
        draft: parsed.draft,
        messages,
    })
}

fn read_bounded(path: &Path) -> Result<String, String> {
    // Checked before opening: opening a pipe would wait for a writer.
    if !fs::metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(format!("larger than {MAX_FILE_BYTES} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "not UTF-8".to_owned())
}

fn profile_catalogs(profile: &Path) -> Vec<Catalog> {
    let entries = match fs::read_dir(profile.join("locales")) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn(format!("locales: cannot be read: {error}"));
            }
            return Vec::new();
        }
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "toml")
                // A copy of the template is not a translation.
                && !path
                    .file_stem()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case(ENGLISH))
        })
        .collect();
    paths.sort();
    if paths.len() > MAX_FILES {
        warn(format!(
            "locales: more than {MAX_FILES} catalogs; the rest are ignored"
        ));
        paths.truncate(MAX_FILES);
    }
    paths
        .iter()
        .filter_map(|path| {
            let file = format!(
                "locales/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            );
            let tag = path.file_stem().and_then(|stem| stem.to_str());
            match read_bounded(path) {
                Ok(text) => read_catalog(&file, tag.unwrap_or_default(), &text),
                Err(error) => {
                    warn(format!("{file}: {error}; ignored"));
                    None
                }
            }
        })
        .collect()
}

/// Load the shipped catalogs and those in `<profile>/locales`, remember the
/// user's languages and apply the default settings.
pub fn init(profile: Option<&Path>, system: Vec<String>) {
    let mut catalogs = profile.map(profile_catalogs).unwrap_or_default();
    catalogs.extend(SHIPPED.iter().filter_map(|(tag, text)| {
        read_catalog(&format!("{tag}.toml"), tag, text)
            .filter(|c| shipped_usable(c.draft, cfg!(debug_assertions)))
    }));
    {
        let mut state = STATE.write().unwrap_or_else(PoisonError::into_inner);
        state.catalogs = catalogs.into_iter().map(Arc::new).collect();
        state.system = system;
    }
    apply(None, None);
}

/// The catalog tag for `wanted`: exact, else with subtags dropped.
fn matching<'a>(wanted: &str, tags: &[&'a str]) -> Option<&'a str> {
    let mut wanted = wanted;
    loop {
        if let Some(tag) = tags.iter().find(|tag| tag.eq_ignore_ascii_case(wanted)) {
            return Some(tag);
        }
        wanted = wanted.rsplit_once('-')?.0;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Resolved<'a> {
    English,
    Catalog(&'a str),
    Missing,
}

fn is_english(tag: &str) -> bool {
    tag.split('-')
        .next()
        .is_some_and(|language| language.eq_ignore_ascii_case(ENGLISH))
}

/// The language a setting stands for. `catalogs` holds tag and draft flag;
/// drafts are only used when asked for by name.
fn resolve<'a>(setting: &str, system: &[String], catalogs: &[(&'a str, bool)]) -> Resolved<'a> {
    let follow_system = setting.eq_ignore_ascii_case(SYSTEM);
    let tags: Vec<&str> = catalogs
        .iter()
        .filter(|(tag, _)| {
            // A tag is a draft only when every catalog of it is one.
            !follow_system
                || catalogs
                    .iter()
                    .any(|(other, draft)| !draft && other.eq_ignore_ascii_case(tag))
        })
        .map(|(tag, _)| *tag)
        .collect();
    let wanted: Vec<&str> = if follow_system {
        system
            .iter()
            .map(String::as_str)
            .filter(|tag| !matches!(*tag, "" | "C" | "POSIX"))
            .collect()
    } else {
        vec![setting]
    };
    for wanted in wanted {
        if let Some(tag) = matching(wanted, &tags) {
            return Resolved::Catalog(tag);
        }
        if is_english(wanted) {
            return Resolved::English;
        }
    }
    Resolved::Missing
}

fn chain(
    locale: &str,
    fallback: &str,
    system: &[String],
    catalogs: &[Arc<Catalog>],
) -> Vec<Arc<Catalog>> {
    let tags: Vec<(&str, bool)> = catalogs.iter().map(|c| (c.tag.as_str(), c.draft)).collect();
    let first = resolve(locale, system, &tags);
    if first == Resolved::English {
        return Vec::new();
    }
    let mut chosen: Vec<&str> = Vec::new();
    for resolved in [first, resolve(fallback, system, &tags)] {
        if let Resolved::Catalog(tag) = resolved {
            if !chosen.iter().any(|known| known.eq_ignore_ascii_case(tag)) {
                chosen.push(tag);
            }
        }
    }
    chosen
        .iter()
        .flat_map(|tag| {
            catalogs
                .iter()
                .filter(|c| c.tag.eq_ignore_ascii_case(tag))
                .cloned()
        })
        .collect()
}

/// Select the language and the fallback language. A value that is not a
/// language stands for the default, as an absent one does: [`SYSTEM`] and
/// [`ENGLISH`].
pub fn apply(locale: Option<&str>, fallback: Option<&str>) {
    let locale = locale
        .filter(|tag| *tag == SYSTEM || valid_tag(tag))
        .unwrap_or(SYSTEM);
    let fallback = fallback.filter(|tag| valid_tag(tag)).unwrap_or(ENGLISH);
    let mut state = STATE.write().unwrap_or_else(PoisonError::into_inner);
    let pseudo = cfg!(debug_assertions) && locale.eq_ignore_ascii_case(PSEUDO);
    let active = if pseudo {
        Vec::new()
    } else {
        chain(locale, fallback, &state.system, &state.catalogs)
    };
    if state.pseudo != pseudo || state.active != active {
        state.pseudo = pseudo;
        state.active = active;
        GENERATION.fetch_add(1, Ordering::SeqCst);
    }
}

/// `ui.locale` and `ui.fallback_locale` as written in `config.toml`. The file
/// is only read; the rest of the configuration is the service's to check and
/// to warn about.
#[must_use]
pub fn saved_choice(config_toml: &Path) -> (Option<String>, Option<String>) {
    let table = fs::read_to_string(config_toml)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok());
    let saved = |key| {
        let value = table.as_ref()?.get("ui")?.get(key)?;
        value.as_str().map(str::to_string)
    };
    (saved("locale"), saved("fallback_locale"))
}

/// Changes when the strings to show change.
#[must_use]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

/// The languages that can be selected, by tag.
#[must_use]
pub fn languages() -> Vec<Language> {
    let state = STATE.read().unwrap_or_else(PoisonError::into_inner);
    let mut languages: Vec<Language> = Vec::new();
    let mut named: HashSet<String> = HashSet::new();
    for catalog in &state.catalogs {
        let key = catalog.tag.to_ascii_lowercase();
        let index = languages
            .iter()
            .position(|l| l.tag.eq_ignore_ascii_case(&key))
            .unwrap_or_else(|| {
                languages.push(Language {
                    tag: catalog.tag.clone(),
                    name: catalog.tag.clone(),
                    draft: true,
                });
                languages.len() - 1
            });
        languages[index].draft &= catalog.draft;
        if let Some(name) = &catalog.name {
            if named.insert(key) {
                languages[index].name.clone_from(name);
            }
        }
    }
    languages.sort_by(|a, b| a.tag.cmp(&b.tag));
    languages
}

/// The first usable translation of `id` in `catalogs`.
fn translated(
    catalogs: &[Arc<Catalog>],
    id: &str,
    count: Option<&str>,
    english: &str,
) -> Option<&'static str> {
    for catalog in catalogs {
        let (text, is_form) = match catalog.messages.get(id) {
            Some(catalog::Message::Text(text)) => (*text, false),
            Some(catalog::Message::Plural(forms)) => {
                let form = |wanted| {
                    forms
                        .iter()
                        .find(|(category, _)| *category == wanted)
                        .map(|(_, text)| *text)
                };
                let chosen = match count {
                    Some(count) => count
                        .trim_start_matches('-')
                        .parse()
                        .ok()
                        .and_then(|n| form(plural::category(&catalog.tag, n))),
                    None => None,
                };
                // Without a number, the most general form there is.
                let chosen = chosen
                    .or_else(|| form(Category::Other))
                    .or_else(|| form(Category::Many));
                match chosen {
                    Some(text) => (text, true),
                    None => continue,
                }
            }
            None => continue,
        };
        // With a number, the caller fills {count} in whether English has it or not.
        if catalog::same_placeholders(text, english, count.is_some(), is_form) {
            return Some(text);
        }
        warn(format!(
            "{}: {id}: placeholders differ from English; skipped",
            catalog.tag
        ));
    }
    None
}

fn find<'a>(id: &str, count: Option<&str>, english: &'a str) -> &'a str {
    let state = STATE.read().unwrap_or_else(PoisonError::into_inner);
    // A format symbol, such as the decimal point, is not prose to lengthen.
    if state.pseudo && !id.starts_with("format.") {
        let mut cache = lock(&PSEUDO_CACHE);
        if let Some(known) = cache.get(english) {
            return known;
        }
        let made = intern(pseudo::transform(english));
        cache.insert(english.to_owned(), made);
        return made;
    }
    translated(&state.active, id, count, english).unwrap_or(english)
}

/// The text to show for `id`, whose English text is `english`.
#[must_use]
pub fn lookup<'a>(id: &str, english: &'a str) -> &'a str {
    find(id, None, english)
}

/// Like [`lookup`] for a text about `count` things; `count` is a whole number.
/// The caller fills in `{count}`.
#[must_use]
pub fn plural<'a>(id: &str, count: &str, english: &'a str) -> &'a str {
    find(id, Some(count), english)
}

#[cfg(test)]
mod tests;
