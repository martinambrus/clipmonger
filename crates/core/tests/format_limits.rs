use clipmonger_core::config::{format_class, MonitorConfig, CANONICAL_FORMATS};

#[test]
fn format_limit_class_mapping_and_boundaries() {
    let expected = ["text", "text", "html", "rtf", "image", "files"];
    let cfg: MonitorConfig = serde_json::from_value(serde_json::json!({
        "format_limits": {"text": 3, "html": 2, "rtf": 0}
    }))
    .unwrap();
    for (mime, class) in CANONICAL_FORMATS.iter().zip(expected) {
        assert_eq!(format_class(mime), Some(class));
    }
    assert_eq!(format_class("application/x-custom"), None);
    assert!(!cfg.exceeds_format_limit("text/plain", 3));
    assert!(cfg.exceeds_format_limit("text/plain;charset=utf-8", 4));
    assert!(cfg.exceeds_format_limit("text/html", 3));
    assert!(!cfg.exceeds_format_limit("text/rtf", u64::MAX));
    assert!(!cfg.exceeds_format_limit("image/png", u64::MAX));
}

#[test]
fn format_limit_drops_individual_formats_and_refuses_all_dropped() {
    let cfg: MonitorConfig = serde_json::from_value(serde_json::json!({
        "format_limits": {"text": 3, "html": 2}
    }))
    .unwrap();
    let mut payloads = vec![
        ("text/plain".into(), b"ok".to_vec()),
        ("text/html".into(), b"<p>ok</p>".to_vec()),
    ];
    assert!(cfg.filter_format_limits(&mut payloads));
    assert_eq!(payloads, vec![("text/plain".into(), b"ok".to_vec())]);
    let mut all = vec![("text/plain".into(), b"long".to_vec())];
    assert!(!cfg.filter_format_limits(&mut all));
    assert_eq!(all, Vec::<(String, Vec<u8>)>::new());
}

#[test]
fn format_limits_config_roundtrip_and_validation() {
    use clipmonger_core::config::{parse_format_limits, Config};
    let mut cfg = Config::default();
    assert_eq!(cfg.monitor.format_limits, std::collections::BTreeMap::new());
    assert_eq!(cfg.history.max_images, 0);
    cfg.monitor.format_limits = parse_format_limits("html=1048576, image=0").unwrap();
    cfg.history.max_images = 25;
    let serialized = cfg.to_toml().unwrap();
    let loaded: Config = toml::from_str(&serialized).unwrap();
    assert_eq!(loaded, cfg);
    for invalid in ["typo=4", "html=-1", "html=1, html=2", "html=abc", "html=1,"] {
        assert!(parse_format_limits(invalid).is_err(), "{invalid}");
    }
    assert_eq!(
        parse_format_limits("").unwrap(),
        std::collections::BTreeMap::new()
    );
    let dir = std::env::temp_dir().join(format!("cm-unknown-limits-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        "[history]\nmax_items=12\n[monitor.format_limits]\ntypos=1\nhtml=4",
    )
    .unwrap();
    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.history.max_items, 12);
    assert_eq!(loaded.monitor.format_limits["typos"], 1);
    loaded.save(&path).unwrap();
    assert_eq!(
        Config::load(&path).unwrap().monitor.format_limits,
        loaded.monitor.format_limits
    );
    assert!(!loaded.monitor.exceeds_format_limit("typos", 20));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn format_limits_text_drop_also_drops_rich_text_copies() {
    let mut cfg = MonitorConfig::default();
    cfg.format_limits.insert("text".into(), 2);
    let mut payloads = vec![
        ("text/plain".into(), b"large".to_vec()),
        ("text/html".into(), b"<b>x</b>".to_vec()),
        ("application/rtf".into(), b"{x}".to_vec()),
    ];
    assert!(!cfg.filter_format_limits(&mut payloads));
    assert_eq!(payloads, Vec::<(String, Vec<u8>)>::new());
    cfg.format_limits.insert("rtf".into(), 2);
    assert!(cfg.exceeds_format_limit("application/rtf", 3));
    assert_eq!(format_class("application/rtf"), Some("rtf"));
}
