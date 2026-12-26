//! Clipmonger core: clip model, store, config, search, history policy.
//! No tokio in this crate (seg-02 S8).

pub mod cf_html;
pub mod config;
pub mod config_stage;
mod db_open;
pub mod entropy;
pub mod error;
pub mod hash;
pub mod i18n;
pub mod ignore_patterns;
pub mod key_file;
pub mod model;
pub mod plain_text;
pub mod plugin;
pub mod policy;
pub mod runtime_log;
pub mod search_matcher;
pub mod settings_transfer;
mod sql_text_stream;
pub mod store;
pub mod store_files;
pub(crate) mod substring_matcher;
pub mod temp_folder;
pub mod text_transform;
pub mod transfer;
pub mod uri_search;

pub use config::{AppPaths, Config, PasteDelivery};
pub use error::{BackendKind, CoreError};
pub use store::convert;
pub use store::{
    EditError, GcReport, InsertOutcome, PayloadSnapshot, PermGroup, PermanentRef, Store,
};

pub const APP_IDENTITY: &str = "clipmonger";

/// Desktop application id (reverse DNS): the `.desktop` file name, the
/// Wayland window `app_id` and the id the daemon registers with the portal.
pub const DESKTOP_APP_ID: &str = "com.martinambrus.clipmonger";

/// Windows class name of the popup window: the backend finds an open popup by it.
pub const POPUP_WINDOW_CLASS: &str = "ClipmongerPopup";

/// Desktop id of the daemon's hidden entry, which declares the `KWin`
/// interfaces the daemon uses.
pub const DESKTOP_DAEMON_ID: &str = "com.martinambrus.clipmonger.daemon";
