use std::process::Command;

#[test]
fn init_preserves_existing_config_and_check_names_invalid_field() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("chatd/config.toml");
    let run = |verb: &str| {
        Command::new(env!("CARGO_BIN_EXE_chatd"))
            .arg("--config")
            .arg(&path)
            .args(["config", verb])
            .output()
            .unwrap()
    };
    assert!(run("path").status.success());
    assert!(!path.exists());
    assert!(run("init").status.success());
    assert!(run("check").status.success());
    let invalid = "[budget]\nproactive_cloud_calls_per_day = 30\n";
    std::fs::write(&path, invalid).unwrap();
    run("init");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
    let check = run("check");
    assert!(!check.status.success());
    assert!(String::from_utf8_lossy(&check.stderr).contains("proactive_cloud_calls_per_day"));
}
