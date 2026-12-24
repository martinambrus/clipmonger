//! `export` and `import`, run by the daemon as jobs, and `permanent-list`,
//! which it answers in pages.

use std::collections::HashSet;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clipmonger_core::temp_folder::TempFolder;
use clipmonger_core::transfer::record::MAX_TOTAL_BYTES;
use clipmonger_ipc::{client::Client, proto::IpcError};
use serde_json::{json, Value};

use super::config::{absolute, print_plan, printable, reason_words, rows, unshown};
use super::interrupt;

#[derive(clap::Args)]
#[allow(clippy::struct_excessive_bools)] // one per command-line switch
pub(super) struct ExportArgs {
    /// The file to write, or `-` for JSON Lines on stdout.
    file: PathBuf,
    /// Export the history.
    #[arg(long)]
    history: bool,
    /// Export every permanent clip.
    #[arg(long)]
    permanent: bool,
    /// Export the permanent clips of this group only; may be repeated.
    #[arg(long, value_name = "NAME")]
    group: Vec<String>,
    /// Export the settings (ZIP only).
    #[arg(long)]
    settings: bool,
    /// Name the program each history clip came from.
    #[arg(long)]
    sources: bool,
    /// Replace an existing file.
    #[arg(long)]
    overwrite: bool,
    /// Default: jsonl for `-` and names ending in .jsonl, else zip.
    #[arg(long, value_parser = ["zip", "jsonl"])]
    format: Option<String>,
}

#[derive(clap::Args)]
pub(super) struct ImportArgs {
    /// An export ZIP or JSON Lines file, `-` for stdin, or ArsClip's data:
    /// its clips*.dat file, its program folder or a ZIP of it.
    #[allow(clippy::doc_markdown)] // shown by --help as written
    file: PathBuf,
    /// Also apply the settings the file holds.
    #[arg(long)]
    settings: bool,
    /// Import what the summary lists.
    #[arg(long)]
    yes: bool,
}

fn local(code: &str, error: impl std::fmt::Display) -> IpcError {
    IpcError::new(code, error.to_string())
}

/// A folder only this user can read, for what passes through stdin or
/// stdout; the daemon cannot use this process's pipes.
struct PrivateDir(TempFolder);

impl PrivateDir {
    fn new() -> Result<Self, IpcError> {
        TempFolder::new("cm-transfer-")
            .map(Self)
            .map_err(|e| local("temp", e))
    }

    /// Copy stdin into a new file of this folder.
    fn spool_stdin(&self) -> Result<PathBuf, IpcError> {
        let path = self.0.path().join("import");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path).map_err(|e| local("temp", e))?;
        // Made here, so that no file appears once the folder is being removed.
        let copied = interrupt::unless_asked(move || {
            let mut input = std::io::stdin().lock().take(MAX_TOTAL_BYTES + 1);
            std::io::copy(&mut input, &mut file)
        })
        .ok_or_else(stopped)?
        .map_err(|e| local("stdin_failed", e))?;
        if copied > MAX_TOTAL_BYTES {
            return Err(local("stdin_failed", "the input is too large"));
        }
        Ok(path)
    }
}

/// The error of a command that Ctrl+C stopped, worded as the daemon words it.
fn stopped() -> IpcError {
    local("cancelled", "cancelled")
}

/// How a command that did not fail ended.
enum End {
    /// The export or import was carried out.
    Finished,
    /// Nothing was written or imported; the exit code says why.
    Without(u8),
}

/// The exit of a command that may have been asked to stop. One that finished
/// all the same did what was asked before, so it succeeds. `what` and `done`
/// name the command: "export" and "exported".
fn stoppable(result: Result<End, IpcError>, what: &str, done: &str) -> Result<ExitCode, IpcError> {
    let asked = interrupt::asked();
    match result {
        Ok(End::Finished) => {
            if asked {
                eprintln!("Ctrl+C came too late: the {what} had already finished");
            }
            Ok(ExitCode::SUCCESS)
        }
        Ok(End::Without(code)) if !asked => Ok(ExitCode::from(code)),
        Err(error) if !asked => Err(error),
        stopped => {
            match stopped.err().filter(|error| error.message != "cancelled") {
                Some(error) => {
                    eprintln!("{error}");
                    eprintln!("interrupted");
                }
                None => eprintln!("interrupted; nothing was {done}"),
            }
            Ok(ExitCode::from(interrupt::EXIT_CODE))
        }
    }
}

/// Start a job and wait for its result, showing progress on stderr. Ctrl+C
/// cancels the job; its end is still waited for, as it may hold our files.
fn run_job(client: &Client, method: &str, params: Value, doing: &str) -> Result<Value, IpcError> {
    if interrupt::asked() {
        return Err(stopped());
    }
    let job = client.call(method, params)?["job"].clone();
    let mut cancelled = false;
    let terminal = std::io::stderr().is_terminal();
    let mut shown = Instant::now();
    loop {
        if interrupt::asked() && !cancelled {
            client.call("transfer.cancel", json!({"job": job}))?;
            cancelled = true;
        }
        let status = client.call("transfer.status", json!({"job": job}))?;
        let running = status["state"] == "running";
        let done = status["done"].as_u64().unwrap_or(0);
        let total = status["total"].as_u64().unwrap_or(0);
        let count = if total == 0 {
            done.to_string()
        } else {
            format!("{done}/{total}")
        };
        if terminal {
            eprint!("\r{doing}: {count}");
            if !running {
                eprintln!();
            }
        } else if !running || shown.elapsed() >= Duration::from_secs(1) {
            eprintln!("{doing}: {count}");
            shown = Instant::now();
        }
        if running {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if status["state"] == "done" {
            return Ok(status["result"].clone());
        }
        let text = |key: &str| status["error"][key].as_str().unwrap_or("unknown");
        return Err(local(text("code"), text("message")));
    }
}

pub(super) fn export(client: &Client, args: &ExportArgs) -> Result<ExitCode, IpcError> {
    interrupt::watch();
    stoppable(run_export(client, args), "export", "exported")
}

fn run_export(client: &Client, args: &ExportArgs) -> Result<End, IpcError> {
    let stdout = args.file.as_os_str() == "-";
    let format = args.format.as_deref().unwrap_or_else(|| {
        let jsonl = args
            .file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
        if stdout || jsonl {
            "jsonl"
        } else {
            "zip"
        }
    });
    if stdout && format != "jsonl" {
        eprintln!("only JSON Lines can be written to stdout");
        return Ok(End::Without(2));
    }
    let everything = !(args.history || args.permanent || args.settings) && args.group.is_empty();
    let permanents = if args.group.is_empty() {
        Value::from(args.permanent || everything)
    } else {
        json!(args.group)
    };
    let private = stdout.then(PrivateDir::new).transpose()?;
    let path = match &private {
        Some(dir) => absolute(&dir.0.path().join("export.jsonl"))?,
        None => absolute(&args.file)?,
    };
    let params = json!({
        "path": path,
        "history": args.history || everything,
        "permanents": permanents,
        // JSON Lines has no place for them, so "everything" leaves them out.
        "settings": args.settings || everything && format == "zip",
        "sources": args.sources,
        "format": format,
        "overwrite": args.overwrite,
    });
    let result = run_job(client, "transfer.export", params, "exporting").map_err(|mut error| {
        if error.code == "target_exists" {
            error.message = "the file already exists; use --overwrite to replace it".into();
        }
        error
    })?;
    if private.is_some() {
        if interrupt::asked() {
            return Err(stopped());
        }
        let mut file = std::fs::File::open(&path).map_err(|e| local("read", e))?;
        interrupt::unless_asked(move || {
            let mut out = std::io::stdout().lock();
            std::io::copy(&mut file, &mut out)?;
            out.flush()
        })
        // Part of it may be out by now, so this is not "nothing".
        .ok_or_else(|| local("cancelled", "the output is not complete"))?
        .map_err(|e| local("write", e))?;
    }
    let number = |value: &Value| value.as_u64().unwrap_or(0);
    let settings = if result["settings"] == true {
        " and the settings"
    } else {
        ""
    };
    eprintln!(
        "exported {} history clips, {} permanent clips{settings}",
        number(&result["history"]),
        number(&result["permanents"])
    );
    for (key, why) in [
        ("deleted", "deleted meanwhile"),
        ("unreadable", "unreadable"),
        ("without_content", "without stored content"),
        ("over_limit", "too large to import again"),
        ("not_paste", "not a paste clip"),
        ("changed", "changed during the export"),
    ] {
        let count = number(&result["skipped"][key]);
        if count > 0 {
            eprintln!("skipped {count}: {why}");
        }
    }
    eprintln!("warning: anyone who gets the exported file can read everything in it");
    Ok(End::Finished)
}

pub(super) fn import(client: &Client, args: &ImportArgs) -> Result<ExitCode, IpcError> {
    interrupt::watch();
    stoppable(run_import(client, args), "import", "imported")
}

fn run_import(client: &Client, args: &ImportArgs) -> Result<End, IpcError> {
    let private = (args.file.as_os_str() == "-")
        .then(PrivateDir::new)
        .transpose()?;
    let path = match &private {
        Some(dir) => absolute(&dir.spool_stdin()?)?,
        None => absolute(&args.file)?,
    };
    let plan = run_job(
        client,
        "transfer.plan",
        json!({"path": path, "settings": args.settings}),
        "checking",
    )?;
    print_summary(&plan, args.settings);
    if let Some(message) = unshown(&plan["settings"]).next().filter(|_| args.settings) {
        if args.yes {
            return Err(local("too_large", message));
        }
        eprintln!("nothing was imported; without --settings the clips can be imported");
        return Ok(End::Without(2));
    }
    if !args.yes {
        eprintln!("nothing was imported; run with --yes to import");
        return Ok(End::Without(2));
    }
    let applied = run_job(
        client,
        "transfer.apply",
        json!({
            "path": path,
            "digest": plan["digest"],
            "settings": args.settings,
            "settings_digest": plan["settings"]["digest"],
        }),
        "importing",
    )?;
    println!(
        "imported {} history clips, {} permanent clips",
        applied["history"]["new"], applied["permanents"]["new"]
    );
    if applied.get("settings").is_some() {
        println!(
            "changed {} settings",
            rows(&applied["settings"], "changes").len()
        );
    }
    Ok(End::Finished)
}

/// What the import would do, without any clip content.
fn print_summary(plan: &Value, settings: bool) {
    let text = |value: &Value| printable(value.as_str().unwrap_or_default());
    let reasons = |value: &Value| -> Vec<(String, u64)> {
        value
            .as_object()
            .into_iter()
            .flatten()
            .map(|(why, count)| (why.replace('_', " "), count.as_u64().unwrap_or(0)))
            .collect()
    };
    for (key, what) in [("history", "history"), ("permanents", "permanent clips")] {
        let counts = &plan[key];
        let refused = reasons(&counts["refused"]);
        println!(
            "{what}: {} new, {} already there, {} deleted here, {} refused",
            counts["new"],
            counts["duplicate"],
            counts["deleted"],
            refused.iter().map(|(_, count)| count).sum::<u64>()
        );
        for (why, count) in refused {
            println!("  refused, {why}: {count}");
            if why == "history limit" && count > 0 {
                println!(
                    "  Imported clips never push out yours. Raise History maximum items \
                     (or the other history limits) first to import them."
                );
            }
        }
    }
    for (why, count) in reasons(&plan["lines_refused"]) {
        println!("records refused, {why}: {count}");
    }
    let more = |list: &str| {
        let count = plan[list]["count"].as_u64().unwrap_or(0);
        let shown = rows(&plan[list], "items").len() as u64;
        if count > shown {
            println!("  and {} more", count - shown);
        }
    };
    for group in rows(&plan["new_groups"], "items") {
        println!("new group: {}", text(group));
    }
    more("new_groups");
    for item in rows(&plan["renamed"], "items") {
        println!(
            "renamed in {}: {} -> {}",
            text(&item["group"]),
            text(&item["from"]),
            text(&item["to"])
        );
    }
    more("renamed");
    for item in rows(&plan["hotkeys_added"], "items") {
        println!(
            "hotkey added to {}/{}: {}",
            text(&item["group"]),
            text(&item["name"]),
            text(&item["hotkey"])
        );
    }
    for item in rows(&plan["hotkeys_dropped"], "items") {
        println!(
            "hotkey dropped from {}/{}: {} ({})",
            text(&item["group"]),
            text(&item["name"]),
            text(&item["hotkey"]),
            reason_words(&text(&item["why"])).replace('_', " ")
        );
    }
    more("hotkeys_dropped");
    for field in rows(plan, "unknown_fields") {
        println!("unknown field ignored: {}", text(field));
    }
    if let Some(count) = plan["unknown_types"].as_u64().filter(|count| *count > 0) {
        println!("records of an unknown type skipped: {count}");
    }
    for message in rows(plan, "messages") {
        println!("note: {}", text(message));
    }
    if plan["only_listed_programs_not_applied"] == true {
        println!("note: \"only listed programs\" does not apply to imported clips");
    }
    if let Some(error) = plan.get("settings_error") {
        println!("settings cannot be imported: {}", text(&error["message"]));
    } else if let Some(reply) = plan.get("settings") {
        if settings {
            print_plan(reply);
        } else {
            println!("the file holds settings; add --settings to apply them");
        }
    }
}

/// Every page of `permanent.list` as one reply.
pub(super) fn permanent_list(client: &Client) -> Result<Value, IpcError> {
    let mut reply = client.call("permanent.list", json!({}))?;
    let mut next = reply["next_offset"].as_u64();
    let mut offset = 0;
    // An offset that does not advance would ask for the same page for ever.
    while let Some(wanted) = next.filter(|wanted| *wanted > offset) {
        offset = wanted;
        let mut page = client.call("permanent.list", json!({"offset": offset}))?;
        next = page["next_offset"].as_u64();
        if let Some(more) = page["oversized"].as_u64().filter(|more| *more > 0) {
            reply["oversized"] = Value::from(reply["oversized"].as_u64().unwrap_or(0) + more);
        }
        if let (Some(all), Some(more)) = (
            reply["permanents"].as_array_mut(),
            page["permanents"].as_array_mut(),
        ) {
            all.append(more);
        }
    }
    let listed: HashSet<String> = rows(&reply, "permanents")
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    // The first page repeated the hotkeys of the clips on later ones.
    if let Some(extra) = reply.get_mut("extra_hotkeys").and_then(Value::as_array_mut) {
        extra.retain(|entry| !entry["id"].as_str().is_some_and(|id| listed.contains(id)));
    }
    if reply.get("truncated").is_some() {
        reply["truncated"] = Value::from(false);
        reply["next_offset"] = Value::Null;
    }
    Ok(reply)
}
