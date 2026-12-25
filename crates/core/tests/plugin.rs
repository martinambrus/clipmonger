//! Plugin folders: manifest, limits, fingerprint and install.

use std::fs;
use std::path::{Path, PathBuf};

use clipmonger_core::plugin::{
    discover, fingerprint, inspect, install, messages, parse_manifest, plain, remove, snapshot,
    valid_id, InstallError, Permission, Problem,
};
use clipmonger_core::temp_folder::TempFolder;

const MANIFEST: &str = r#"id = "demo"
version = "0.1.0"
ipc_range = { min = 1, max = 1 }
entrypoint = "run"
capabilities = ["clips.read", "ui.contribute"]
"#;

fn temp() -> TempFolder {
    TempFolder::new("cm-plugin-test-").unwrap()
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn executable(path: &Path) {
    #[cfg(unix)]
    chmod(path, 0o755);
    #[cfg(not(unix))]
    let _ = path;
}

/// A valid plugin folder `<root>/demo`.
fn plugin(root: &Path, manifest: &str) -> PathBuf {
    let folder = root.join("demo");
    write(&folder.join("plugin.toml"), manifest);
    write(&folder.join("run"), "#!/bin/sh\n");
    executable(&folder.join("run"));
    folder
}

fn with(key: &str, line: &str) -> String {
    let mut lines: Vec<&str> = MANIFEST
        .lines()
        .filter(|old| !old.starts_with(key))
        .collect();
    lines.extend([line, ""]);
    lines.join("\n")
}

fn parsed(text: &str) -> Result<(), Problem> {
    parse_manifest(text.as_bytes()).map(|_| ())
}

fn found(folder: &Path) -> Result<(), Problem> {
    inspect(folder).map(|_| ())
}

fn mark(folder: &Path) -> String {
    fingerprint(folder, "machine-a").unwrap().0
}

fn sparse(path: &Path, length: u64) {
    fs::File::create(path).unwrap().set_len(length).unwrap();
}

/// What a directory holds, sorted.
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn invalid(result: Result<String, InstallError>) -> Problem {
    match result {
        Err(InstallError::Invalid(problem)) => problem,
        other => panic!("not invalid: {other:?}"),
    }
}

#[test]
fn permission_names_round_trip() {
    let names: Vec<&str> = Permission::ALL.iter().map(|one| one.name()).collect();
    assert_eq!(
        names,
        [
            "clips.read",
            "clips.write",
            "paste.execute",
            "events.capture",
            "ui.contribute",
            "config.read"
        ]
    );
    for one in Permission::ALL {
        assert_eq!(Permission::from_name(one.name()), Some(one));
    }
    assert_eq!(Permission::from_name("clips.delete"), None);
}

#[test]
fn problem_codes() {
    let codes: Vec<&str> = [
        Problem::BadManifest,
        Problem::UnknownCapability,
        Problem::BadId,
        Problem::IdMismatch,
        Problem::Entrypoint,
        Problem::Link,
        Problem::TooLarge,
        Problem::TooManyFiles,
        Problem::BadLocale,
        Problem::Unreadable,
    ]
    .iter()
    .map(|problem| problem.code())
    .collect();
    assert_eq!(
        codes,
        [
            "bad_manifest",
            "unknown_capability",
            "bad_id",
            "id_mismatch",
            "entrypoint",
            "link",
            "too_large",
            "too_many_files",
            "bad_locale",
            "unreadable"
        ]
    );
}

#[test]
fn a_full_manifest_is_read() {
    let text = with("locales", r#"locales = ["en", "sk"]"#);
    let manifest = parse_manifest(text.as_bytes()).unwrap();
    assert_eq!(manifest.id, "demo");
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!((manifest.ipc_min, manifest.ipc_max), (1, 1));
    assert_eq!(manifest.entrypoint, "run");
    assert_eq!(
        manifest.permissions,
        [Permission::ClipsRead, Permission::UiContribute]
    );
    assert_eq!(manifest.locales, ["en", "sk"]);
}

#[test]
fn no_capabilities_give_no_permissions() {
    let text = with("capabilities", "capabilities = []");
    let manifest = parse_manifest(text.as_bytes()).unwrap();
    assert_eq!(manifest.permissions, []);
}

#[test]
fn bad_toml_is_refused() {
    assert_eq!(parsed("id = "), Err(Problem::BadManifest));
    assert_eq!(
        parse_manifest(b"\xff\xfe").map(|_| ()),
        Err(Problem::BadManifest)
    );
}

#[test]
fn an_unknown_capability_is_refused() {
    let text = with("capabilities", r#"capabilities = ["clips.read", "net"]"#);
    assert_eq!(parsed(&text), Err(Problem::UnknownCapability));
}

#[test]
fn a_duplicate_capability_is_refused() {
    let text = with(
        "capabilities",
        r#"capabilities = ["clips.read", "clips.read"]"#,
    );
    assert_eq!(parsed(&text), Err(Problem::BadManifest));
}

#[test]
fn an_unknown_key_is_refused() {
    assert_eq!(
        parsed(&with("homepage", r#"homepage = "x""#)),
        Err(Problem::BadManifest)
    );
    let text = with("ipc_range", "ipc_range = { min = 1, max = 1, mid = 1 }");
    assert_eq!(parsed(&text), Err(Problem::BadManifest));
}

#[test]
fn a_missing_key_is_refused() {
    for key in ["id", "version", "ipc_range", "entrypoint", "capabilities"] {
        let text = with(key, "");
        assert_eq!(parsed(&text), Err(Problem::BadManifest), "without {key}");
    }
}

#[test]
fn a_version_must_be_short_printable_ascii() {
    for version in [String::new(), "1".repeat(33), "1\\n2".into(), "1.é".into()] {
        let text = with("version", &format!("version = \"{version}\""));
        assert_eq!(parsed(&text), Err(Problem::BadManifest), "{version}");
    }
}

#[test]
fn an_ipc_range_must_include_one() {
    for (min, max) in [(2, 3), (0, 0), (2, 1)] {
        let text = with(
            "ipc_range",
            &format!("ipc_range = {{ min = {min}, max = {max} }}"),
        );
        assert_eq!(parsed(&text), Err(Problem::BadManifest), "{min}..{max}");
    }
}

#[test]
fn ids() {
    for id in ["a", "demo", "0.a_b-c", "com10", "a.con", &"a".repeat(64)] {
        assert!(valid_id(id), "{id}");
    }
    for id in [
        "",
        "..",
        "a..b",
        "a.",
        ".a",
        "-a",
        "_a",
        "Demo",
        "a b",
        "a/b",
        "a\\b",
        "é",
        "enabled",
        "con",
        "prn",
        "aux",
        "nul.x",
        "com0",
        "com9.a",
        "lpt1",
        &"a".repeat(65),
    ] {
        assert!(!valid_id(id), "{id}");
    }
}

#[test]
fn a_manifest_with_a_bad_id_is_refused() {
    for id in ["../demo", "enabled", "con", "nul.x", "a.", "Demo"] {
        let text = with("id ", &format!("id = \"{id}\""));
        assert_eq!(parsed(&text), Err(Problem::BadId), "{id}");
    }
}

#[test]
fn an_entry_point_must_stay_inside_by_its_name() {
    for entry in [
        "",
        "../x",
        "/bin/sh",
        "a/../../x",
        "C:/x",
        "a\\\\x",
        "./run",
        "a//b",
        "a/",
    ] {
        let text = with("entrypoint", &format!("entrypoint = \"{entry}\""));
        assert_eq!(parsed(&text), Err(Problem::Entrypoint), "{entry}");
    }
}

#[test]
fn locales_must_be_valid_tags() {
    let many: Vec<String> = (0..21).map(|n| format!("\"en-x{n:02}\"")).collect();
    for list in [
        r#""../en""#.to_string(),
        r#""en", "en""#.into(),
        many.join(","),
    ] {
        let text = with("locales", &format!("locales = [{list}]"));
        assert_eq!(parsed(&text), Err(Problem::BadLocale), "{list}");
    }
}

#[test]
fn a_huge_manifest_is_refused() {
    let text = format!("{MANIFEST}#{}\n", "x".repeat(64 * 1024));
    assert_eq!(parsed(&text), Err(Problem::TooLarge));
    let root = temp();
    let folder = plugin(root.path(), &text);
    assert_eq!(found(&folder), Err(Problem::TooLarge));
}

#[test]
fn a_valid_folder_is_accepted() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    let package = inspect(&folder).unwrap();
    assert_eq!(package.manifest.id, "demo");
    assert!(package.entrypoint.is_absolute());
    assert_eq!(package.entrypoint, folder.join("run"));
}

#[test]
fn the_folder_is_named_after_the_id() {
    let root = temp();
    let folder = plugin(root.path(), &with("id ", r#"id = "other""#));
    assert_eq!(found(&folder), Err(Problem::IdMismatch));
}

#[test]
fn a_folder_needs_a_manifest() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    fs::remove_file(folder.join("plugin.toml")).unwrap();
    assert_eq!(found(&folder), Err(Problem::BadManifest));
    assert_eq!(found(&root.path().join("gone")), Err(Problem::Unreadable));
}

#[test]
fn an_entry_point_must_be_a_file() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    fs::remove_file(folder.join("run")).unwrap();
    assert_eq!(found(&folder), Err(Problem::Entrypoint), "missing");
    fs::create_dir(folder.join("run")).unwrap();
    assert_eq!(found(&folder), Err(Problem::Entrypoint), "directory");
}

#[cfg(unix)]
#[test]
fn an_entry_point_must_be_executable() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    chmod(&folder.join("run"), 0o644);
    assert_eq!(found(&folder), Err(Problem::Entrypoint));
}

#[cfg(windows)]
#[test]
fn windows_finds_the_exe() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    fs::rename(folder.join("run"), folder.join("run.exe")).unwrap();
    assert_eq!(inspect(&folder).unwrap().entrypoint, folder.join("run.exe"));
}

#[test]
fn listed_locale_files_must_be_there() {
    let root = temp();
    let folder = plugin(root.path(), &with("locales", r#"locales = ["en"]"#));
    assert_eq!(found(&folder), Err(Problem::BadLocale));
    write(&folder.join("locales/en.toml"), "[messages]\n");
    assert_eq!(found(&folder), Ok(()));
    sparse(&folder.join("locales/en.toml"), 64 * 1024 + 1);
    assert_eq!(found(&folder), Err(Problem::TooLarge));
}

#[cfg(unix)]
#[test]
fn a_link_anywhere_is_refused() {
    use std::os::unix::fs::symlink;
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    write(&root.path().join("outside/file"), "x");

    fs::remove_file(folder.join("run")).unwrap();
    symlink("/bin/sh", folder.join("run")).unwrap();
    assert_eq!(found(&folder), Err(Problem::Link), "entry point");
    fs::remove_file(folder.join("run")).unwrap();
    write(&folder.join("run"), "#!/bin/sh\n");
    executable(&folder.join("run"));

    for (name, target) in [("file", "outside/file"), ("dir", "outside")] {
        let link = folder.join(name);
        symlink(root.path().join(target), &link).unwrap();
        assert_eq!(found(&folder), Err(Problem::Link), "{name}");
        assert_eq!(snapshot(&folder).map(|_| ()), Err(Problem::Link), "{name}");
        fs::remove_file(link).unwrap();
    }

    let real = root.path().join("real");
    fs::rename(&folder, &real).unwrap();
    symlink(&real, &folder).unwrap();
    assert_eq!(found(&folder), Err(Problem::Link), "the folder");
    let slashed = PathBuf::from(format!("{}/", folder.display()));
    assert_eq!(found(&slashed), Err(Problem::Link), "with a slash");
}

#[cfg(unix)]
#[test]
fn only_regular_files_are_accepted() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    let _socket = std::os::unix::net::UnixListener::bind(folder.join("s")).unwrap();
    assert_eq!(found(&folder), Err(Problem::Unreadable));
}

#[test]
fn a_folder_has_a_size_limit() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    sparse(&folder.join("big"), 64 * 1024 * 1024);
    assert_eq!(found(&folder), Err(Problem::TooLarge));
}

#[test]
fn a_folder_has_a_file_limit() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    for n in 0..498 {
        write(&folder.join(format!("f{n}")), "");
    }
    assert_eq!(found(&folder), Ok(()), "500 files");
    write(&folder.join("more"), "");
    assert_eq!(found(&folder), Err(Problem::TooManyFiles));
}

#[test]
fn a_folder_has_a_folder_limit() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    for n in 0..501 {
        fs::create_dir(folder.join(format!("d{n}"))).unwrap();
    }
    assert_eq!(found(&folder), Err(Problem::TooManyFiles));
}

#[test]
fn a_folder_has_a_depth_limit() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    write(&folder.join("1/2/3/4/5/6/7/8"), "");
    assert_eq!(found(&folder), Ok(()), "depth 8");
    write(&folder.join("a/2/3/4/5/6/7/8/9"), "");
    assert_eq!(found(&folder), Err(Problem::TooLarge));
}

#[test]
fn the_fingerprint_has_the_stated_form() {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    write(&folder.join("a/b"), "data");
    let mut expected = Sha256::new();
    expected.update(b"clipmonger-plugin-v1\0machine-a\0demo\0");
    for (path, content) in [
        ("a/b", "data"),
        ("plugin.toml", MANIFEST),
        ("run", "#!/bin/sh\n"),
    ] {
        expected.update(path.as_bytes());
        expected.update([0]);
        expected.update((content.len() as u64).to_le_bytes());
        expected.update(content.as_bytes());
    }
    let expected = expected
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        });
    assert_eq!(mark(&folder), expected);
}

#[test]
fn the_fingerprint_sees_every_change() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    write(&folder.join("lib/a"), "one");
    let first = mark(&folder);
    assert_eq!(mark(&folder), first);

    write(&folder.join("lib/a"), "two");
    assert_ne!(mark(&folder), first, "content");
    write(&folder.join("lib/a"), "one");
    assert_eq!(mark(&folder), first, "reverted");

    fs::rename(folder.join("lib/a"), folder.join("lib/b")).unwrap();
    assert_ne!(mark(&folder), first, "rename");
    fs::rename(folder.join("lib/b"), folder.join("lib/a")).unwrap();

    write(&folder.join(".hidden"), "");
    assert_ne!(mark(&folder), first, "added");
    fs::remove_file(folder.join(".hidden")).unwrap();

    fs::remove_file(folder.join("lib/a")).unwrap();
    assert_ne!(mark(&folder), first, "removed");
}

#[test]
fn a_file_of_finder_changes_nothing_and_cannot_be_the_program() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    let (before, state) = (mark(&folder), snapshot(&folder).unwrap());
    write(&folder.join("data/x"), "x");
    let with_data = mark(&folder);
    assert_ne!(with_data, before);
    fs::remove_dir_all(folder.join("data")).unwrap();
    write(&folder.join(".DS_Store"), "one");
    assert_eq!(mark(&folder), before);
    assert_eq!(snapshot(&folder).unwrap(), state);
    write(&folder.join("data/x"), "x");
    write(&folder.join("data/.DS_Store"), "two");
    assert_eq!(mark(&folder), with_data);
    // Only that very name is passed over.
    write(&folder.join("data/.ds_store2"), "three");
    assert_ne!(mark(&folder), with_data);

    let installed = root.path().join("plugins");
    install(&folder, &installed, false).unwrap();
    assert!(!installed.join("demo/.DS_Store").exists());
    assert!(!installed.join("demo/data/.DS_Store").exists());

    let program = with("entrypoint", "entrypoint = \".DS_Store\"");
    write(&folder.join("plugin.toml"), &program);
    executable(&folder.join(".DS_Store"));
    assert!(found(&folder).is_err());
}

#[test]
fn the_fingerprint_is_of_one_computer() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    assert_ne!(mark(&folder), fingerprint(&folder, "machine-b").unwrap().0);
}

#[test]
fn a_bad_folder_has_no_fingerprint() {
    let root = temp();
    let folder = plugin(root.path(), &with("id ", r#"id = "other""#));
    assert_eq!(
        fingerprint(&folder, "machine-a").map(|_| ()),
        Err(Problem::IdMismatch)
    );
}

#[test]
fn a_snapshot_differs_after_a_same_size_edit() {
    let root = temp();
    let folder = plugin(root.path(), MANIFEST);
    write(&folder.join("a"), "one");
    let first = snapshot(&folder).unwrap();
    assert_eq!(snapshot(&folder).unwrap(), first);
    // Past the granularity of the file system's clock.
    std::thread::sleep(std::time::Duration::from_millis(50));
    write(&folder.join("a"), "two");
    assert_ne!(snapshot(&folder).unwrap(), first);
}

#[test]
fn discover_lists_folders() {
    let root = temp();
    let plugins = root.path().join("plugins");
    assert_eq!(discover(&plugins), Vec::<String>::new());
    for name in ["b", "a", ".incoming-1"] {
        fs::create_dir_all(plugins.join(name)).unwrap();
    }
    write(&plugins.join("file"), "");
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere", plugins.join("c")).unwrap();
    let expected: &[&str] = if cfg!(unix) {
        &["a", "b", "c"]
    } else {
        &["a", "b"]
    };
    assert_eq!(discover(&plugins), expected);
    for n in 0..120 {
        fs::create_dir(plugins.join(format!("p{n:03}"))).unwrap();
    }
    assert_eq!(discover(&plugins).len(), 100);
}

#[test]
fn install_copies_the_folder() {
    let root = temp();
    let source = root.path().join("some name");
    fs::rename(plugin(root.path(), MANIFEST), &source).unwrap();
    write(&source.join("lib/data"), "data");
    fs::create_dir(source.join("empty")).unwrap();
    let plugins = root.path().join("profile/plugins");

    assert_eq!(install(&source, &plugins, false).unwrap(), "demo");
    assert_eq!(names(&plugins), ["demo"]);
    let copy = plugins.join("demo");
    assert_eq!(names(&copy), ["empty", "lib", "plugin.toml", "run"]);
    assert_eq!(fs::read_to_string(copy.join("lib/data")).unwrap(), "data");
    assert_eq!(found(&copy), Ok(()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |name| fs::metadata(copy.join(name)).unwrap().permissions().mode();
        assert_ne!(mode("run") & 0o100, 0);
        assert_eq!(mode("lib/data") & 0o111, 0);
    }
}

#[test]
fn install_replaces_only_when_asked() {
    let root = temp();
    let source = plugin(root.path(), MANIFEST);
    let plugins = root.path().join("plugins");
    install(&source, &plugins, false).unwrap();
    write(&plugins.join("demo/old"), "");
    write(&source.join("new"), "");

    assert!(matches!(
        install(&source, &plugins, false),
        Err(InstallError::Exists)
    ));
    assert_eq!(names(&plugins.join("demo")), ["old", "plugin.toml", "run"]);

    install(&source, &plugins, true).unwrap();
    assert_eq!(names(&plugins), ["demo"]);
    assert_eq!(names(&plugins.join("demo")), ["new", "plugin.toml", "run"]);
}

#[test]
fn a_refused_install_keeps_the_old_folder() {
    let root = temp();
    let source = plugin(root.path(), MANIFEST);
    let plugins = root.path().join("plugins");
    install(&source, &plugins, false).unwrap();
    fs::remove_file(source.join("run")).unwrap();

    assert_eq!(
        invalid(install(&source, &plugins, true)),
        Problem::Entrypoint
    );
    assert_eq!(names(&plugins), ["demo"]);
    assert_eq!(names(&plugins.join("demo")), ["plugin.toml", "run"]);
}

#[cfg(unix)]
#[test]
fn install_refuses_links() {
    use std::os::unix::fs::symlink;
    let root = temp();
    let source = plugin(root.path(), MANIFEST);
    let plugins = root.path().join("plugins");
    fs::create_dir(&plugins).unwrap();
    let link = root.path().join("link");
    symlink(&source, &link).unwrap();
    assert_eq!(invalid(install(&link, &plugins, false)), Problem::Link);

    symlink("/etc/passwd", source.join("secret")).unwrap();
    assert_eq!(invalid(install(&source, &plugins, false)), Problem::Link);
    assert_eq!(names(&plugins), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn a_failed_copy_leaves_nothing() {
    let root = temp();
    let source = plugin(root.path(), MANIFEST);
    write(&source.join("z"), "");
    chmod(&source.join("z"), 0);
    // Root reads everything.
    if fs::File::open(source.join("z")).is_ok() {
        return;
    }
    let plugins = root.path().join("plugins");
    assert!(install(&source, &plugins, false).is_err());
    assert_eq!(names(&plugins), Vec::<String>::new());
}

#[test]
fn install_refuses_the_plugins_folder_and_what_is_in_it() {
    let root = temp();
    let plugins = root.path().join("plugins");
    let inside = plugin(&plugins, MANIFEST);
    for source in [&inside, &plugins] {
        assert!(matches!(
            install(source, &plugins, true),
            Err(InstallError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput
        ));
    }
    assert_eq!(names(&plugins), ["demo"]);
    assert_eq!(names(&inside), ["plugin.toml", "run"]);
}

#[test]
fn remove_deletes_one_folder() {
    let root = temp();
    let plugins = root.path().join("plugins");
    plugin(&plugins, MANIFEST);
    fs::create_dir(plugins.join("other")).unwrap();
    remove(&plugins, "demo").unwrap();
    assert_eq!(names(&plugins), ["other"]);
    for name in [
        "..",
        "",
        ".",
        "../plugins",
        "other/..",
        ".hidden",
        "No such",
    ] {
        assert!(remove(&plugins, name).is_err(), "{name}");
    }
    assert!(plugins.is_dir());
}

#[test]
fn remove_deletes_a_listed_folder_that_is_no_plugin() {
    let root = temp();
    let plugins = root.path().join("plugins");
    fs::create_dir_all(plugins.join("My Plugin/deep")).unwrap();
    fs::create_dir(plugins.join(".kept Folder")).unwrap();
    assert!(remove(&plugins, "My Plugin/deep").is_err());
    assert!(remove(&plugins, ".kept Folder").is_err());
    remove(&plugins, "My Plugin").unwrap();
    assert!(!plugins.join("My Plugin").exists());
    assert!(plugins.join(".kept Folder").is_dir());
}

#[cfg(unix)]
#[test]
fn remove_unlinks_a_link_and_keeps_its_target() {
    let root = temp();
    let plugins = root.path().join("plugins");
    fs::create_dir(&plugins).unwrap();
    let target = plugin(root.path(), MANIFEST);
    std::os::unix::fs::symlink(&target, plugins.join("demo")).unwrap();
    remove(&plugins, "demo").unwrap();
    assert_eq!(names(&plugins), Vec::<String>::new());
    assert_eq!(names(&target), ["plugin.toml", "run"]);
}

#[test]
fn messages_take_the_first_wanted_language() {
    let root = temp();
    let folder = plugin(root.path(), &with("locales", r#"locales = ["en", "sk"]"#));
    write(
        &folder.join("locales/en.toml"),
        "[messages]\n\"demo.name\" = \"Demo\"\n\"demo.count\" = \"Count\\nall\"\n\"other.name\" = \"x\"\n\"menu.paste\" = \"x\"\n",
    );
    write(
        &folder.join("locales/sk.toml"),
        "[messages]\n\"demo.name\" = \"Ukážka\"\n",
    );
    let package = inspect(&folder).unwrap();
    let texts = messages(&folder, &package, &["sk", "en"]);
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert_eq!(texts["demo.name"], "Ukážka");
    assert_eq!(texts["demo.count"], "Countall");
}

#[test]
fn plain_removes_what_is_not_shown() {
    assert_eq!(plain("  a\nb\r\tc  ", 80), "abc");
    assert_eq!(
        plain(
            "a\u{202e}b\u{2028}c\u{2066}d\u{200b}e\u{feff}f\u{fffa}g\u{e0041}h\u{2064}i",
            80
        ),
        "abcdefghi"
    );
    assert_eq!(plain("Počet slov", 80), "Počet slov");
}

#[test]
fn plain_cuts_at_a_character() {
    assert_eq!(plain(&"é".repeat(100), 80), "é".repeat(80));
    assert_eq!(plain("ab cd", 3), "ab");
}
