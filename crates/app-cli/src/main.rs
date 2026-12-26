//! `clipmonger-cli`: thin JSON-over-IPC client for the daemon.
//!
//! Daemon down means exit 1 with `daemon not running` on stderr; daemon up
//! prints the JSON result on stdout with exit 0.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use clipmonger_core::i18n::{self, messages};
#[cfg(any(target_os = "macos", test))]
use clipmonger_core::store_files;
use serde_json::Value;

mod add;
mod config;
mod interrupt;
mod transfer;
mod unlock;

#[derive(Parser)]
#[command(name = "clipmonger-cli")]
struct Cli {
    /// Profile directory shared with the daemon.
    #[arg(long)]
    profile_dir: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Store stdin in history without changing the clipboard.
    Add {
        #[arg(long, default_value = "text/plain;charset=utf-8", value_parser = add::parse_mime)]
        mime: String,
    },
    /// Read, export or import settings.
    Config {
        #[command(subcommand)]
        cmd: config::ConfigCmd,
    },
    /// Export history, permanent clips and settings to a file; with no
    /// part named, all of them.
    Export(transfer::ExportArgs),
    /// List what a file would add; with --yes, import it.
    Import(transfer::ImportArgs),
    /// Daemon status including capabilities.
    Status,
    /// Recent history as JSON.
    List,
    /// One clip by id.
    Get {
        /// Clip id.
        id: String,
    },
    /// Paste one clip by id.
    Paste {
        /// Clip id.
        id: String,
    },
    /// Put a history clip on the clipboard without pasting.
    Copy { id: String },
    /// Put a permanent clip on the clipboard without pasting.
    CopyPermanent { id: String },
    /// Ask the daemon to show its popup.
    #[command(name = "show-popup")]
    ShowPopup,
    /// Toggle clipboard monitoring.
    #[command(name = "toggle-monitor")]
    ToggleMonitor,
    /// Do not store the next copy (for example a password), then capture
    /// as usual again.
    #[command(name = "ignore-next")]
    IgnoreNext,
    /// Execute a permanent clip by id.
    #[command(name = "exec-permanent")]
    ExecPermanent {
        /// Permanent clip id.
        id: String,
    },
    /// List permanent clips as JSON.
    #[command(name = "permanent-list")]
    PermanentList,
    /// Create a permanent clip.
    #[command(name = "permanent-create")]
    PermanentCreate {
        /// Group name.
        group: String,
        /// Clip name.
        name: String,
        /// Text to paste.
        body: String,
        /// Optional per-clip hotkey chord.
        #[arg(long)]
        hotkey: Option<String>,
    },
    /// Delete a permanent clip by id (its hotkey is released).
    #[command(name = "permanent-delete")]
    PermanentDelete {
        /// Permanent clip id.
        id: String,
    },
    /// Forget deleted clips at once.
    #[command(name = "purge-removed")]
    PurgeRemoved,
    /// Delete every history clip except pinned ones; permanent clips are
    /// kept. Needs --yes.
    #[command(name = "clear-history")]
    ClearHistory {
        /// Confirm deleting the history.
        #[arg(long)]
        yes: bool,
    },
    /// Database size, schema version and clip counts as JSON; with --check
    /// also the full integrity check (`health`).
    #[command(name = "db-info")]
    DbInfo {
        /// Run the full integrity check too.
        #[arg(long)]
        check: bool,
    },
    /// Compact the database; prints the size before and after.
    #[command(name = "db-compact")]
    DbCompact,
    /// Unlock an encrypted history; the passphrase is one line of stdin.
    Unlock,
    /// Lock an encrypted history now.
    Lock,
    /// History encryption.
    Encryption {
        #[command(subcommand)]
        cmd: EncryptionCmd,
    },
    /// Stop the serving daemon.
    Stop,
    /// macOS: stop Clipmonger, remove its start-on-login agent and, with
    /// --delete-history, the profile; then drag Clipmonger.app to the Trash.
    Uninstall {
        /// Also delete the profile (history, settings, permanent clips).
        #[arg(long)]
        delete_history: bool,
    },
}

#[derive(Subcommand)]
enum EncryptionCmd {
    /// Whether the history is encrypted and locked, as JSON.
    Status,
}

/// Exit-1 refusal used whenever the daemon cannot be reached.
fn daemon_down() -> ! {
    eprintln!("{}", messages::text("cli.daemon_down"));
    std::process::exit(1);
}

/// Prefer `<profile>/rendezvous.json`, else any `*.json` with a `socket` key.
fn find_rendezvous(profile: &Path) -> Option<Value> {
    let preferred = profile.join("rendezvous.json");
    if let Ok(text) = std::fs::read_to_string(&preferred) {
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            if value.get("socket").and_then(Value::as_str).is_some() {
                return Some(value);
            }
        }
    }
    let entries = std::fs::read_dir(profile).ok()?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        if value.get("socket").and_then(Value::as_str).is_some() {
            return Some(value);
        }
    }
    None
}

/// Read one trimmed non-JSON line from a token file candidate.
fn read_token_file(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() || trimmed.starts_with('{') || trimmed.lines().count() != 1 {
        return None;
    }
    Some(trimmed)
}

/// Prefer `<profile>/token`, else another `*token*` file.
fn find_token(profile: &Path) -> Option<String> {
    for name in ["token", "daemon.token", "auth.token", "ipc.token"] {
        if let Some(token) = read_token_file(&profile.join(name)) {
            return Some(token);
        }
    }
    let entries = std::fs::read_dir(profile).ok()?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let is_token = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains("token"));
        if path.is_file() && is_token {
            if let Some(token) = read_token_file(&path) {
                return Some(token);
            }
        }
    }
    None
}

fn connect(profile: &Path) -> clipmonger_ipc::client::Client {
    let rendezvous = find_rendezvous(profile).unwrap_or_else(|| daemon_down());
    let socket = rendezvous
        .get("socket")
        .and_then(Value::as_str)
        .unwrap_or_else(|| daemon_down())
        .to_string();
    let token = find_token(profile).unwrap_or_else(|| daemon_down());
    clipmonger_ipc::client::Client::connect(Path::new(&socket), &token)
        .unwrap_or_else(|_| daemon_down())
}

/// Speak the language the profile asks for. Its `config.toml` is only read,
/// so this works without the service.
fn use_language(profile: &Path) {
    i18n::init(Some(profile), i18n::system_locales());
    let (locale, fallback) = i18n::saved_choice(&profile.join("config.toml"));
    i18n::apply(locale.as_deref(), fallback.as_deref());
    for warning in i18n::take_warnings() {
        eprintln!(
            "{}",
            messages::filled("cli.warning", &[("message", &warning)])
        );
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let profile = cli.profile_dir;
    use_language(&profile);
    if let Cmd::Uninstall { delete_history } = cli.cmd {
        return uninstall(&profile, delete_history);
    }
    if matches!(cli.cmd, Cmd::ClearHistory { yes: false }) {
        eprintln!("{}", messages::text("cli.clear_needs_yes"));
        return ExitCode::from(2);
    }

    if let Cmd::Add { mime } = &cli.cmd {
        return add::run(&profile, mime);
    }
    if matches!(cli.cmd, Cmd::Unlock) {
        return unlock::run(&profile);
    }
    let client = connect(&profile);
    let own_output = match &cli.cmd {
        Cmd::Config { cmd } => Some(config::run(&client, cmd)),
        Cmd::Export(args) => Some(transfer::export(&client, args)),
        Cmd::Import(args) => Some(transfer::import(&client, args)),
        _ => None,
    };
    if let Some(result) = own_output {
        return match result {
            Ok(code) => code,
            Err(error) => print_result(Err(error), false),
        };
    }
    if matches!(cli.cmd, Cmd::PermanentList) {
        return print_result(transfer::permanent_list(&client), false);
    }

    let (method, params, is_stop) = match &cli.cmd {
        Cmd::Status => ("status", serde_json::json!({}), false),
        Cmd::List => ("history.list", serde_json::json!({}), false),
        Cmd::Get { id } => ("history.get", serde_json::json!({"clip": id}), false),
        Cmd::Paste { id } => ("paste.execute", serde_json::json!({"clip": id}), false),
        Cmd::Copy { id } => (
            "paste.execute",
            serde_json::json!({"clip": id, "deliver":"clipboard"}),
            false,
        ),
        Cmd::CopyPermanent { id } => (
            "permanent.exec",
            serde_json::json!({"id": id, "deliver":"clipboard"}),
            false,
        ),
        Cmd::ShowPopup => (
            "popup.open",
            serde_json::json!({"capture_target": true}),
            false,
        ),
        Cmd::ToggleMonitor => ("monitor.set", serde_json::json!({"toggle": true}), false),
        Cmd::IgnoreNext => ("monitor.set", serde_json::json!({"skip_next": true}), false),
        Cmd::ExecPermanent { id } => ("permanent.exec", serde_json::json!({"id": id}), false),
        Cmd::PermanentCreate {
            group,
            name,
            body,
            hotkey,
        } => (
            "permanent.create",
            match hotkey {
                Some(hotkey) => {
                    serde_json::json!({"group": group, "name": name, "body": body, "hotkey": hotkey})
                }
                None => serde_json::json!({"group": group, "name": name, "body": body}),
            },
            false,
        ),
        Cmd::PermanentDelete { id } => ("permanent.delete", serde_json::json!({"id": id}), false),
        Cmd::PurgeRemoved => ("history.purge_removed", serde_json::json!({}), false),
        Cmd::ClearHistory { .. } => ("history.clear", serde_json::json!({}), false),
        Cmd::DbInfo { check } => ("db.info", serde_json::json!({"check": check}), false),
        Cmd::DbCompact => ("db.compact", serde_json::json!({}), false),
        Cmd::Lock => ("encryption.lock", serde_json::json!({}), false),
        Cmd::Encryption {
            cmd: EncryptionCmd::Status,
        } => ("encryption.status", serde_json::json!({}), false),
        Cmd::Stop => ("daemon.stop", serde_json::json!({}), true),
        Cmd::Add { .. }
        | Cmd::Uninstall { .. }
        | Cmd::Config { .. }
        | Cmd::Export(_)
        | Cmd::Import(_)
        | Cmd::PermanentList
        | Cmd::Unlock => unreachable!("handled above"),
    };

    if params.get("deliver").is_some() {
        match takes_deliver(&client) {
            Ok(true) => {}
            Ok(false) => {
                eprintln!("{}", messages::text("cli.service_too_old"));
                return ExitCode::from(1);
            }
            // Send nothing, and say what went wrong.
            Err(error) => return print_result(Err(error), false),
        }
    }
    print_result(client.call(method, params), is_stop)
}

/// Whether the running service knows `deliver`. An older one ignores it and
/// pastes into the focused window.
fn takes_deliver(
    client: &clipmonger_ipc::client::Client,
) -> Result<bool, clipmonger_ipc::proto::IpcError> {
    let status = client.call("status", serde_json::json!({}))?;
    Ok(status
        .get("paste_params")
        .and_then(Value::as_array)
        .is_some_and(|list| list.iter().any(|item| item == "deliver")))
}

fn print_result(result: Result<Value, clipmonger_ipc::proto::IpcError>, is_stop: bool) -> ExitCode {
    match result {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string(&value).unwrap_or_else(|_| "null".to_string())
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            if is_stop {
                // The daemon may exit before the response flushes; a
                // reachable daemon that accepted the connection counts as
                // stopped.
                ExitCode::SUCCESS
            } else if matches!(
                e.code.as_str(),
                "connection_refused" | "connection_closed" | "io_failed"
            ) {
                daemon_down();
            } else if e.code == "locked" {
                eprintln!("{}", messages::text("cli.locked"));
                ExitCode::from(1)
            } else {
                eprintln!("{e}");
                ExitCode::from(1)
            }
        }
    }
}

/// Files only a Clipmonger profile has; `--delete-history` refuses any
/// other folder.
#[cfg(any(target_os = "macos", test))]
fn is_profile(dir: &Path) -> bool {
    (dir.join(store_files::PLAIN_DB).is_file() || dir.join(store_files::ENCRYPTED_DB).is_file())
        && (dir.join("config.toml").exists() || dir.join("blobs").is_dir())
}

/// Stop the daemon if it answers; a stopped daemon is fine.
#[cfg(target_os = "macos")]
fn stop_daemon(profile: &Path) {
    let Some(socket) = find_rendezvous(profile)
        .and_then(|r| r.get("socket").and_then(Value::as_str).map(str::to_string))
    else {
        return;
    };
    let Some(token) = find_token(profile) else {
        return;
    };
    if let Ok(client) = clipmonger_ipc::client::Client::connect(Path::new(&socket), &token) {
        let _ = client.call("daemon.stop", serde_json::json!({}));
    }
}

#[cfg(target_os = "macos")]
fn uninstall(profile: &Path, delete_history: bool) -> ExitCode {
    const LABEL: &str = "com.martinambrus.clipmonger";
    stop_daemon(profile);
    // The UI and any daemon that did not answer.
    for name in ["clipmonger", "clipmonger-daemon"] {
        let _ = std::process::Command::new("/usr/bin/pkill")
            .args(["-x", name])
            .status();
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let agent = home.join(format!("Library/LaunchAgents/{LABEL}.plist"));
    if agent.exists() {
        let uid = std::process::Command::new("/usr/bin/id")
            .arg("-u")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let _ = std::process::Command::new("/bin/launchctl")
            .args(["bootout", &format!("gui/{uid}/{LABEL}")])
            .stderr(std::process::Stdio::null())
            .status();
        if let Err(e) = std::fs::remove_file(&agent) {
            let values: [(&str, &dyn std::fmt::Display); 2] =
                [("path", &agent.display()), ("error", &e)];
            eprintln!("{}", messages::filled("cli.could_not_remove", &values));
            return ExitCode::from(1);
        }
        println!("{}", messages::text("cli.agent_removed"));
    }
    if delete_history {
        if !is_profile(profile) {
            let path = [("path", &profile.display() as &dyn std::fmt::Display)];
            eprintln!("{}", messages::filled("cli.not_a_profile", &path));
            return ExitCode::from(1);
        }
        if let Err(e) = std::fs::remove_dir_all(profile) {
            let values: [(&str, &dyn std::fmt::Display); 2] =
                [("path", &profile.display()), ("error", &e)];
            eprintln!("{}", messages::filled("cli.could_not_delete", &values));
            return ExitCode::from(1);
        }
        let path = [("path", &profile.display() as &dyn std::fmt::Display)];
        println!("{}", messages::filled("cli.profile_deleted", &path));
    } else {
        let path = [("path", &profile.display() as &dyn std::fmt::Display)];
        println!("{}", messages::filled("cli.history_kept", &path));
    }
    println!("{}", messages::text("cli.stopped_drag"));
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "macos"))]
fn uninstall(profile: &Path, delete_history: bool) -> ExitCode {
    let _ = (profile, delete_history);
    eprintln!("{}", messages::text("cli.uninstall_elsewhere"));
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_with_only_the_encrypted_history_is_one() {
        let dir = std::env::temp_dir().join(format!(
            "cm-is-profile-{:x}",
            clipmonger_core::entropy::random_u64().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "").unwrap();
        assert!(!is_profile(&dir));
        std::fs::write(dir.join(store_files::ENCRYPTED_DB), "x").unwrap();
        assert!(is_profile(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
