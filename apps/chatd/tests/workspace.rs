use std::process::Command;

#[test]
fn workspace_path_is_relative_to_configuration() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    std::fs::write(&config, "[workspace]\ndirectory='files'").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_chatd"))
        .arg("--config")
        .arg(&config)
        .args(["config", "path"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .any(|line| line == format!("workspace={}", root.path().join("files").display()))
    );
}
