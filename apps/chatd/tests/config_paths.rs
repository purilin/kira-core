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

#[test]
fn config_example_exposes_the_persona_and_supported_options() {
    let out = Command::new(env!("CARGO_BIN_EXE_chatd"))
        .args(["config", "example"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let output = String::from_utf8(out.stdout).unwrap();
    for section in [
        "model",
        "persona",
        "server",
        "budget",
        "attention",
        "turn",
        "storage",
        "logging",
        "plugins",
    ] {
        assert!(output.contains(&format!("[{section}]")), "{section}");
    }
    assert_eq!(output, chat_core::config::TEMPLATE);
    let from_example = chat_core::config::Config::parse(&output).unwrap();
    let defaults = chat_core::config::Config::parse("").unwrap();
    assert_eq!(
        from_example.persona.system_prompt,
        defaults.persona.system_prompt
    );
    assert_eq!(
        from_example.attention.max_batch_wait_ms,
        defaults.attention.max_batch_wait_ms
    );
    assert!(chat_core::config::Config::parse("[persona]\nsystem_prompt='  '").is_err());
}
