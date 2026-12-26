//! Clipmonger platform: backend traits, shared types, fakes. No OS code.

pub mod capture_rules;
pub mod chord;
pub mod denylist;
pub mod fakes;
pub mod keys;
pub mod live;
pub mod macos_refusals;
pub mod paste_policy;
pub mod process;
pub mod select_back;
pub mod traits;
pub mod types;

pub use clipmonger_core::APP_IDENTITY;
