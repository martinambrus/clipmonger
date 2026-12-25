//! What the user allowed here: the commands a macro may start and the scripts
//! that are on, each in a file of its own.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use clipmonger_macrolib::{RunOutput, RunSpec};
use sha2::{Digest as _, Sha256};

/// One approved command per line, as [`hash`] writes it. Not in the database,
/// so that no export, backup or other computer carries it.
const FILE: &str = "run-approvals";
/// One script that is on per line: its permanent clip's id and [`script_hash`].
const SCRIPTS: &str = "script-approvals";
const MAX_FILE: u64 = 1 << 20;

pub(super) fn output_name(output: RunOutput) -> &'static str {
    match output {
        RunOutput::None => "none",
        RunOutput::Paste => "paste",
        RunOutput::Clipboard => "clipboard",
        RunOutput::Script => "script",
    }
}

fn hex(digest: Sha256) -> String {
    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Everything the user sees when asked, and the computer it is allowed on.
pub(super) fn hash(machine: &str, shell: bool, spec: &RunSpec) -> String {
    let mut digest = Sha256::new();
    let fields = [
        "clipmonger-run-v1",
        machine,
        if shell { "1" } else { "0" },
        // A declared command gets what the script hands it, so a yes to the
        // same command in the text never covers it.
        match (spec.declared, spec.input) {
            (true, _) => "script",
            (false, true) => "clipboard",
            (false, false) => "none",
        },
        output_name(spec.output),
    ];
    for field in fields {
        digest.update(field.as_bytes());
        digest.update([0]);
    }
    digest.update(spec.command.as_bytes());
    hex(digest)
}

/// A script of one permanent clip on one computer.
pub(super) fn script_hash(machine: &str, id: uuid::Uuid, script: &str) -> String {
    let mut digest = Sha256::new();
    let id = id.to_string();
    for field in ["clipmonger-script-v1", machine, &id] {
        digest.update(field.as_bytes());
        digest.update([0]);
    }
    digest.update(script.as_bytes());
    hex(digest)
}

fn path(profile: &Path, file: &str) -> Option<PathBuf> {
    (!profile.as_os_str().is_empty()).then(|| profile.join(file))
}

pub(super) fn read(profile: &Path, file: &str) -> String {
    let mut text = String::new();
    if let Some(file) = path(profile, file).and_then(|path| open_file(&path)) {
        let _ = file.take(MAX_FILE).read_to_string(&mut text);
    }
    text
}

/// The regular file at `path`. A pipe there must not be waited for.
fn open_file(path: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

pub(super) fn approved(profile: &Path, hash: &str) -> bool {
    read(profile, FILE).lines().any(|line| line == hash)
}

/// Add `hashes`, replacing the file in one step.
pub(super) fn remember(profile: &Path, hashes: &[String]) -> std::io::Result<()> {
    let mut text = read(profile, FILE);
    for hash in hashes {
        text.push_str(hash);
        text.push('\n');
    }
    replace(profile, FILE, &text)
}

pub(super) fn replace(profile: &Path, file: &str, text: &str) -> std::io::Result<()> {
    let Some(path) = path(profile, file) else {
        return Ok(());
    };
    let fresh = path.with_extension("new");
    let _ = std::fs::remove_file(&fresh);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&fresh)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&fresh, &path)
}

pub(super) fn forget(profile: &Path) -> std::io::Result<()> {
    remove(profile, FILE)
}

pub(super) fn remove(profile: &Path, file: &str) -> std::io::Result<()> {
    match path(profile, file).map(std::fs::remove_file) {
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub(super) fn script_on(profile: &Path, id: uuid::Uuid, hash: &str) -> bool {
    let wanted = format!("{id} {hash}");
    read(profile, SCRIPTS).lines().any(|line| line == wanted)
}

/// Turn the script of `id` on for `hash`, or off. The file is left alone when
/// that changes nothing.
pub(super) fn set_script(
    profile: &Path,
    id: uuid::Uuid,
    hash: Option<&str>,
) -> std::io::Result<()> {
    let old = read(profile, SCRIPTS);
    let id = id.to_string();
    let mut new: String = old
        .lines()
        .filter(|line| line.split_once(' ').is_some_and(|(other, _)| other != id))
        .flat_map(|line| [line, "\n"])
        .collect();
    if let Some(hash) = hash {
        let _ = writeln!(new, "{id} {hash}");
    }
    if new == old {
        return Ok(());
    }
    replace(profile, SCRIPTS, &new)
}

pub(super) fn forget_scripts(profile: &Path) -> std::io::Result<()> {
    remove(profile, SCRIPTS)
}

/// What tells this computer apart, when it says.
#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .map(|text| text.trim().to_string())
        .find(|id| !id.is_empty() && id != "uninitialized")
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn machine_id() -> Option<String> {
    let mut id = [0_u8; 16];
    let wait = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: a uuid_t is 16 bytes, and both pointers live through the call.
    let found = unsafe { libc::gethostuuid(id.as_mut_ptr(), &raw const wait) };
    (found == 0 && id != [0; 16]).then(|| format!("{:032x}", u128::from_be_bytes(id)))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(super) fn machine_id() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
    };
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let key = wide("SOFTWARE\\Microsoft\\Cryptography");
    let name = wide("MachineGuid");
    let mut value = [0_u16; 128];
    let mut bytes = u32::try_from(std::mem::size_of_val(&value)).ok()?;
    // SAFETY: the strings are NUL terminated and `bytes` is the buffer's size.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    let length = value.iter().position(|unit| *unit == 0)?;
    let id = String::from_utf16(&value[..length]).ok()?;
    (code == 0 && !id.is_empty()).then_some(id)
}
