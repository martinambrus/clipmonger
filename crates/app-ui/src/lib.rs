//! Popup, tray and lifecycle logic plus the IPC bridge.

#[cfg(feature = "gui")]
pub mod app;
pub mod bar;
pub mod bar_layout;
pub mod chord;
pub mod clip_sets;
pub mod colour;
pub mod config_model;
pub mod feedback;
pub mod foreground;
pub mod ipc_bridge;
pub mod keymap;
pub mod lifecycle;
pub mod linux_tray;
pub mod macro_editor;
pub mod macro_text;
pub mod opener;
pub mod permanents;
pub mod placement;
pub mod plugin_menu;
pub mod plugin_panel;
pub mod popup;
pub mod popup_position;
pub mod profile_connection;
pub mod push;
#[cfg(feature = "gui")]
pub mod qr;
pub mod reset_panel;
#[cfg(feature = "gui")]
pub mod runner;
pub mod search;
pub mod secret;
pub mod shell;
pub mod strings;
pub mod system_theme;
#[cfg(test)]
mod test_dir;
pub mod theme;
#[cfg(feature = "gui")]
pub mod thumbnail_transport;
#[cfg(feature = "gui")]
pub mod thumbnail_worker;
pub mod transfer_panel;
pub mod tray_identity;
pub mod tray_logic;
pub mod update_check;

#[cfg(windows)]
pub mod windows_notice;
