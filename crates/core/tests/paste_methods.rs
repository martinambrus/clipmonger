use clipmonger_core::Config;

#[test]
fn bad_hand_edited_method_is_dropped_without_losing_other_entries() {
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
        .any(|line| line.contains("paste.method_invalid")
            && line.contains("warn")
            && line.contains("popup.paste_chords[0]")
            && !line.contains("kitty")
            && !line.contains("bogus")));
    std::fs::remove_dir_all(profile).unwrap();
    assert_eq!(cfg.popup.paste_chords.len(), 1);
    assert_eq!(cfg.popup.paste_chords[0].app, "xterm");
    assert_eq!(cfg.popup.paste_chords[0].chord, "shift+insert");
}

#[test]
fn method_names_are_trimmed_and_case_insensitive() {
    use clipmonger_core::config::PasteMethod;
    assert_eq!(
        " Ctrl+Shift+V ".parse::<PasteMethod>(),
        Ok(PasteMethod::CtrlShiftV)
    );
    assert_eq!(" TYPE ".parse::<PasteMethod>(), Ok(PasteMethod::Type));
}
