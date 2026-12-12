use clipmonger_core::Config;

#[test]
fn bad_hand_edited_method_falls_back_only_for_that_entry() {
    let profile = std::env::temp_dir().join(format!("paste-method-log-{}", uuid::Uuid::now_v7()));
    clipmonger_core::runtime_log::init_global(&profile, clipmonger_core::runtime_log::Role::Daemon)
        .unwrap();
    let path = std::env::temp_dir().join(format!("paste-method-{}.toml", uuid::Uuid::now_v7()));
    std::fs::write(&path, "[popup]\npaste_chords = [{app='kitty', chord='bogus'}, {app='xterm', chord='shift+insert'}]\n").unwrap();
    let cfg = Config::load(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let lines = clipmonger_core::runtime_log::global_tail(
        &profile,
        clipmonger_core::runtime_log::Role::Daemon,
        10,
    )
    .unwrap();
    assert!(lines
        .iter()
        .any(|line| line.contains("paste.method_invalid") && line.contains("warn")));
    std::fs::remove_dir_all(profile).unwrap();
    assert_eq!(cfg.popup.paste_chords[0].chord, "ctrl+v");
    assert_eq!(cfg.popup.paste_chords[1].chord, "shift+insert");
}
