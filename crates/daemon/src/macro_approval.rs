//! What the user allowed `[RUN]` to start: the file of approvals and the
//! question that adds to it.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use clipmonger_macrolib::{RunOutput, RunSpec};
use sha2::{Digest as _, Sha256};

/// One approved command per line, as [`hash`] writes it. Not in the database,
/// so that no export, backup or other computer carries it.
const FILE: &str = "run-approvals";
const MAX_FILE: u64 = 1 << 20;

pub(super) fn output_name(output: RunOutput) -> &'static str {
    match output {
        RunOutput::None => "none",
        RunOutput::Paste => "paste",
        RunOutput::Clipboard => "clipboard",
        RunOutput::Script => "script",
    }
}

/// Everything the user sees when asked, and the computer it is allowed on.
pub(super) fn hash(machine: &str, shell: bool, spec: &RunSpec) -> String {
    let mut digest = Sha256::new();
    let fields = [
        "clipmonger-run-v1",
        machine,
        if shell { "1" } else { "0" },
        if spec.input { "clipboard" } else { "none" },
        output_name(spec.output),
    ];
    for field in fields {
        digest.update(field.as_bytes());
        digest.update([0]);
    }
    digest.update(spec.command.as_bytes());
    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn path(profile: &Path) -> Option<PathBuf> {
    (!profile.as_os_str().is_empty()).then(|| profile.join(FILE))
}

fn read(profile: &Path) -> String {
    let mut text = String::new();
    if let Some(file) = path(profile).and_then(|path| std::fs::File::open(path).ok()) {
        let _ = file.take(MAX_FILE).read_to_string(&mut text);
    }
    text
}

pub(super) fn approved(profile: &Path, hash: &str) -> bool {
    read(profile).lines().any(|line| line == hash)
}

/// Add `hashes`, replacing the file in one step.
pub(super) fn remember(profile: &Path, hashes: &[String]) -> std::io::Result<()> {
    let Some(path) = path(profile) else {
        return Ok(());
    };
    let mut text = read(profile);
    for hash in hashes {
        text.push_str(hash);
        text.push('\n');
    }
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
    match path(profile).map(std::fs::remove_file) {
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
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
