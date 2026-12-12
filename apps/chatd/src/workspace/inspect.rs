//! File inspection uses the same descriptor-relative boundary as workspace.read.
//! A command receives only a bounded snapshot on stdin, never a path or arguments from chat.
use super::*;
use std::{path::PathBuf, process::Stdio, time::Duration};
const PROGRAMS: &[(&str, &[&str])] = &[
    ("wc", &["-l", "-w", "-c"]),
    ("sha256sum", &[]),
    ("head", &["-n", "20"]),
    ("tail", &["-n", "20"]),
];

fn program(name: &str) -> Option<(PathBuf, &'static [&'static str])> {
    let (binary, args) = PROGRAMS.iter().find(|(key, _)| *key == name)?;
    [
        option_env!("KIRA_COREUTILS"),
        Some("/usr/bin"),
        Some("/run/current-system/sw/bin"),
    ]
    .into_iter()
    .flatten()
    .map(|base| Path::new(base).join(binary))
    .find(|path| path.is_absolute() && path.is_file())
    .map(|path| (path, *args))
}

impl Workspace {
    pub(crate) const COMMAND: &'static str = "workspace.command";
    pub(crate) fn available_commands() -> Vec<&'static str> {
        PROGRAMS
            .iter()
            .filter_map(|(name, _)| program(name).map(|_| *name))
            .collect()
    }
    pub(crate) fn command_spec() -> Option<ToolSpec> {
        let names = Self::available_commands();
        if names.is_empty() {
            return None;
        }
        Some(ToolSpec {
            id: Self::COMMAND.into(), category:"files".into(), effect:EffectKind::Read,
            description:"Inspect one shared workspace file (up to 256 KiB). wc counts lines, words and bytes. head/tail show 20 lines. sha256sum computes a checksum.".into(),
            usage:"Use a relative path and one command name. Shell and extra arguments are unavailable.".into(),
            input_schema:json!({"type":"object","properties":{"path":{"type":"string","minLength":1,"maxLength":1024},"command":{"type":"string","enum":names}},"required":["path","command"],"additionalProperties":false}),
            output_schema:json!({"type":"object"}),activity_kind:None,min_role:None,
        })
    }
    fn command_input(&self, path: &str) -> io::Result<File> {
        let (_, input) = self.open_file(path)?;
        let mut snapshot = tempfile::tempfile()?;
        let limit = 256 * 1024;
        if io::copy(&mut input.take(limit + 1), &mut snapshot)? > limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        snapshot.rewind()?;
        Ok(snapshot)
    }
    async fn inspect(command: &str, input: File) -> io::Result<Value> {
        let (program, args) = program(command).ok_or(io::ErrorKind::InvalidInput)?;
        let output = tokio::process::Command::new(program)
            .args(args)
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::from(input))
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await?;
        if !output.status.success() {
            return Err(io::Error::other("command failed"));
        }
        let text = String::from_utf8(output.stdout).map_err(|_| io::ErrorKind::InvalidData)?;
        let length = text.floor_char_boundary(3072.min(text.len()));
        Ok(json!({"command":command,"stdout":&text[..length],"truncated":length<text.len()}))
    }
    pub(crate) async fn command(self: std::sync::Arc<Self>, action: &Action) -> ActionStatus {
        let Some(spec) = Self::command_spec() else {
            return ActionStatus::Rejected;
        };
        let Some(args) = action.arguments.as_ref().filter(|v| {
            action.effect == Some(spec.effect) && matches_schema(v, &spec.input_schema)
        }) else {
            return ActionStatus::Rejected;
        };
        let path = args["path"].as_str().unwrap().to_owned();
        let file = match tokio::task::spawn_blocking(move || self.command_input(&path)).await {
            Ok(Ok(input)) => input,
            Ok(Err(e)) if e.kind() == io::ErrorKind::FileTooLarge => {
                return ActionStatus::RejectedWith(json!({"code":"too_large"}));
            }
            _ => return ActionStatus::RejectedWith(json!({"code":"file_unavailable"})),
        };
        match tokio::time::timeout(
            Duration::from_secs(3),
            Self::inspect(args["command"].as_str().unwrap(), file),
        )
        .await
        {
            Ok(Ok(value)) => ActionStatus::checked_output(value, &spec.output_schema),
            Ok(Err(_)) => ActionStatus::RejectedWith(json!({"code":"inspection_failed"})),
            Err(_) => ActionStatus::RejectedWith(json!({"code":"inspection_timeout"})),
        }
    }

    pub(super) fn search(&self, path: &str, query: &str) -> io::Result<Value> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let root = components(path)?.join("/");
        let mut dirs = vec![(root, 0)];
        let mut hits = Vec::new();
        let mut scanned = 0;
        let mut partial = false;
        'scan: while let Some((parent, depth)) = dirs.pop() {
            let dir = self.directory(components(&parent)?, false)?;
            for entry in fs::Dir::read_from(&dir)? {
                let entry = entry?;
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                if matches!(name, "." | "..") || name.starts_with(".kira-tmp-") {
                    continue;
                }
                if scanned >= 192 || hits.len() >= 8 {
                    partial = true;
                    break 'scan;
                }
                scanned += 1;
                let file = if parent.is_empty() {
                    name.to_owned()
                } else {
                    format!("{parent}/{name}")
                };
                if !Self::valid_destination(&file) {
                    continue;
                }
                let Ok(stat) = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
                    continue;
                };
                match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory if depth < 4 => dirs.push((file, depth + 1)),
                    FileType::Directory => partial = true,
                    FileType::RegularFile => {
                        let Ok((_, fd)) = self.open_file(&file) else {
                            continue;
                        };
                        let mut data = Vec::new();
                        fd.take(32769).read_to_end(&mut data)?;
                        if data.len() > 32768 {
                            partial = true;
                            data.truncate(32768)
                        }
                        let text = String::from_utf8_lossy(&data);
                        let line = (!data.contains(&0))
                            .then(|| {
                                text.lines()
                                    .enumerate()
                                    .find(|(_, s)| s.to_lowercase().contains(&query))
                            })
                            .flatten();
                        if line.is_some() || name.to_lowercase().contains(&query) {
                            hits.push(json!({"path":file,"line":line.map(|(i,_)|i+1),"snippet":line.map(|(_,s)|s.chars().take(120).collect::<String>())}));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(json!({"matches":hits,"scanned":scanned,"truncated":partial}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn command_schema_rejects_extra_arguments_and_limits_file_size() {
        let dir = tempfile::tempdir().unwrap();
        let ws = std::sync::Arc::new(Workspace::open(dir.path()).unwrap());
        let action = |tool: &str, effect: &str, args: Value| {
            serde_json::from_value::<Action>(json!({"client_id":"host:workspace","account":"bot","conversation":"dm","action_id":1,"tool":tool,"effect":effect,"arguments":args})).unwrap()
        };
        let create = action(
            "workspace.write",
            "write",
            json!({"path":"sub/file","data":"ok","create_only":true}),
        );
        assert!(matches!(
            ws.execute(&create),
            ActionStatus::SucceededWith(_)
        ));
        assert!(
            matches!(ws.execute(&create),ActionStatus::RejectedWith(v) if v["code"]=="already_exists")
        );
        let cmd = action(
            "workspace.command",
            "read",
            json!({"path":"sub/file","command":"wc","args":["/"]}),
        );
        assert!(matches!(
            ws.clone().command(&cmd).await,
            ActionStatus::Rejected
        ));
        ws.stage_attachment("large", &vec![0; 256 * 1024 + 1])
            .unwrap()
            .publish_new()
            .unwrap();
        assert_eq!(
            ws.command_input("large").unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
    }

    #[tokio::test]
    async fn file_inspection_stays_in_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        ws.stage_attachment("notes/log", b"Hello\nWorld\n")
            .unwrap()
            .publish_new()
            .unwrap();
        std::os::unix::fs::symlink("notes/log", dir.path().join("shortcut")).unwrap();
        let result = ws.search("", "WORLD").unwrap();
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["matches"][0]["line"], 2);
        assert!(ws.command_input("shortcut").is_err());
        assert!(ws.search("../", "world").is_err());
        assert!(program("wc; ls").is_none());
        if program("wc").is_some() {
            let counts = Workspace::inspect("wc", ws.command_input("notes/log").unwrap())
                .await
                .unwrap();
            assert_eq!(
                counts["stdout"]
                    .as_str()
                    .unwrap()
                    .split_whitespace()
                    .collect::<Vec<_>>(),
                ["2", "2", "12"]
            );
        }
    }
}
