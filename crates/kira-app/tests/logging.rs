use std::process::Command;

#[test]
fn diagnostics_do_not_echo_config_contents() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    std::fs::write(&path, "[logging]\nlevel = 'test-secret-content'\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_chatd"))
        .arg("--config")
        .arg(path)
        .args(["config", "check"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("logging.level"));
    assert!(!stderr.contains("test-secret-content"));
}
