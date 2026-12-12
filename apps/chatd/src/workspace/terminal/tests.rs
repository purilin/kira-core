use super::*;
use serde_json::Value;
use std::os::unix::fs::symlink;

fn call(ws: &Workspace, tool: &str, effect: &str, args: Value) -> ActionStatus {
    let action =
        serde_json::from_value::<Action>(json!({"client_id":"host:workspace","account":"bot",
        "conversation":"dm","action_id":1,"tool":tool,"effect":effect,"arguments":args}))
        .unwrap();
    ws.execute(&action)
}
fn run(ws: &Workspace, line: &str) -> Value {
    match call(ws, Workspace::EXEC, "read", json!({"command":line})) {
        ActionStatus::SucceededWith(v) => v,
        _ => panic!("rejected {line}"),
    }
}
#[test]
fn virtual_commands_support_text_filters_globs_and_existing_actions() {
    let temp = tempfile::tempdir().unwrap();
    let ws = Workspace::open(temp.path()).unwrap();
    for name in [Workspace::EXEC, Workspace::ORGANIZE, Workspace::COMMAND] {
        assert!(Workspace::terminal_spec(name).is_valid())
    }
    ws.stage_attachment(
        "notes/one.txt",
        "旅行 上海\n旅行 成都\nabc\nabc\n".as_bytes(),
    )
    .unwrap()
    .publish_new()
    .unwrap();
    ws.stage_attachment("notes/two words.txt", b"abc\n")
        .unwrap()
        .publish_new()
        .unwrap();
    assert_eq!(run(&ws, "pwd")["stdout"], "/\n");
    assert_eq!(run(&ws, "ls /")["stdout"], "notes/\n");
    assert_eq!(
        run(&ws, "tree | tail -n 1")["stdout"],
        "notes/two words.txt\n"
    );
    assert_eq!(run(&ws, "find . -name '*.txt' | wc -l")["stdout"], "2\n");
    assert_eq!(
        run(&ws, "grep '旅行' notes/*.txt | head -n 1")["stdout"],
        "旅行 上海\n"
    );
    assert_eq!(
        run(&ws, "cat /notes/*.txt | sort | uniq | grep -i ABC")["stdout"],
        "abc\n"
    );
    assert_eq!(run(&ws, "wc 'notes/two words.txt'")["stdout"], "1 1 4\n");
    assert_eq!(
        run(&ws, "sha256sum 'notes/two words.txt'")["stdout"],
        format!("{}\n", crate::digest("abc\n"))
    );
    assert!(
        run(&ws, "diff notes/one.txt 'notes/two words.txt'")["stdout"]
            .as_str()
            .unwrap()
            .contains("-旅行 上海")
    );
    assert!(
        matches!(call(&ws,Workspace::COMMAND,"read",json!({"command":"wc","path":"notes/two words.txt"})),ActionStatus::SucceededWith(v) if v["stdout"]=="1 1 4\n")
    );
}
#[test]
fn rejects_shell_features_escapes_links_and_excessive_input() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let ws = Workspace::open(&root).unwrap();
    std::fs::write(temp.path().join("secret"), b"outside").unwrap();
    symlink(temp.path(), root.join("link")).unwrap();
    std::fs::hard_link(temp.path().join("secret"), root.join("hard")).unwrap();
    ws.stage_attachment("notes/a", &"喵".repeat(4200).into_bytes())
        .unwrap()
        .publish_new()
        .unwrap();
    for line in [
        "cat /../secret",
        "cat /etc/passwd",
        "cat //secret",
        "cat link/secret",
        "cat hard",
        "cat notes/a | mv a b",
        "ls; pwd",
        "cat $(pwd)",
        "cat $HOME",
        "cat notes/a > b",
        "cat notes/a &",
        "sh",
        "cat notes/a || wc",
        "cat notes/a | wc | wc | wc | wc | wc",
        "ls\ncat secret",
        "ls | grep 'unclosed",
        "ls | cat notes/a",
        "rm notes/a",
        "cp notes/a b",
    ] {
        assert!(
            matches!(
                call(&ws, Workspace::EXEC, "read", json!({"command":line})),
                ActionStatus::Rejected | ActionStatus::RejectedWith(_)
            ),
            "{line}"
        );
    }
    let clipped = run(&ws, "cat notes/a");
    assert_eq!(clipped["truncated"], true);
    assert!(clipped["stdout"].as_str().unwrap().len() <= OUTPUT);
    assert_eq!(run(&ws, "ls")["stdout"], "notes/\n");
    for command in ["cp", "mv"] {
        assert!(!matches!(
            call(
                &ws,
                Workspace::ORGANIZE,
                "write",
                json!({"command":command,"path":"link/other","source":"notes/a"})
            ),
            ActionStatus::SucceededWith(_)
        ));
        assert!(!temp.path().join("other").exists());
    }
}
#[test]
fn write_actions_require_correct_effect_and_never_clobber() {
    let temp = tempfile::tempdir().unwrap();
    let ws = Workspace::open(temp.path()).unwrap();
    let organize = |args| call(&ws, Workspace::ORGANIZE, "write", args);
    let mkdir = json!({"command":"mkdir","path":"notes"});
    assert!(matches!(
        call(&ws, Workspace::ORGANIZE, "read", mkdir.clone()),
        ActionStatus::Rejected
    ));
    assert!(!temp.path().join("notes").exists());
    assert!(matches!(organize(mkdir), ActionStatus::SucceededWith(_)));
    assert!(matches!(
        organize(json!({"command":"touch","path":"notes/empty"})),
        ActionStatus::SucceededWith(_)
    ));
    ws.stage_attachment("src", b"abc")
        .unwrap()
        .publish_new()
        .unwrap();
    assert!(matches!(
        organize(json!({"command":"cp","source":"src","path":"notes/copy"})),
        ActionStatus::SucceededWith(_)
    ));
    assert!(
        matches!(organize(json!({"command":"mv","source":"src","path":"notes/empty"})),ActionStatus::RejectedWith(v) if v["code"]=="already_exists")
    );
    assert!(matches!(
        organize(json!({"command":"mv","source":"src","path":"archive/src"})),
        ActionStatus::SucceededWith(_)
    ));
    assert!(ws.open_file("src").is_err());
    assert!(
        matches!(call(&ws,"workspace.write","write",json!({"path":"archive/src","data":"overwrite"})),ActionStatus::RejectedWith(v) if v["code"]=="already_exists")
    );
    assert_eq!(run(&ws, "cat archive/src")["stdout"], "abc");
}
