//! The plugin host, driven through the public daemon with scripted plugins
//! (`examples/scripted_plugin.rs`). `host_*` tests hold even for a host that
//! denies every request; `gate_*` tests need the permissions granted.
//!
//! `cargo test -p clipmonger-daemon` builds the example too. To run only these
//! tests: `cargo build -p clipmonger-daemon --example scripted_plugin`, then
//! `cargo test -p clipmonger-daemon --test plugin_host`.

// Parameters are `json!` literals written at the call.
#![allow(clippy::needless_pass_by_value)]

#[path = "plugin_host/support.rs"]
mod support;

#[path = "plugin_host/gate.rs"]
mod gate;
#[path = "plugin_host/host.rs"]
mod host;
