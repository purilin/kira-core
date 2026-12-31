use super::*;

impl Workspace {
    pub fn search(&self, path: &str, query: &str) -> io::Result<Value> {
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

    pub fn search_scoped(&self, origin: &Scope, path: &str, query: &str) -> io::Result<Value> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (zone, _, physical_parts) = resolve_logical_parts(origin, path)?;
        let physical_root = physical_parts.join("/");
        let strip_prefix = if zone == WorkspaceZone::Session {
            Some(format!("{}/", session_prefix(origin)?.join("/")))
        } else {
            None
        };
        let mut dirs = vec![(physical_root, 0)];
        let mut hits = Vec::new();
        let mut scanned = 0;
        let mut partial = false;
        'scan: while let Some((parent, depth)) = dirs.pop() {
            let dir = match self.directory(components(&parent)?, false) {
                Ok(dir) => dir,
                Err(err) if err.kind() == io::ErrorKind::NotFound && depth == 0 => break,
                Err(err) => return Err(err),
            };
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
                            let logical_file = strip_prefix
                                .as_deref()
                                .and_then(|pfx| file.strip_prefix(pfx))
                                .unwrap_or(&file);
                            hits.push(json!({"path":logical_file,"line":line.map(|(i,_)|i+1),"snippet":line.map(|(_,s)|s.chars().take(120).collect::<String>())}));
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
    #[test]
    fn command_schema_rejects_extra_arguments_and_limits_file_size() {
        let dir = tempfile::tempdir().unwrap();
        let ws = std::sync::Arc::new(Workspace::open(dir.path()).unwrap());
        let action = |tool: &str, effect: &str, args: Value| {
            serde_json::from_value::<Action>(json!({"client_id":"host:workspace","account":"bot","conversation":"dm","origin":{"client_id":"qq","account":"bot","conversation":"dm"},"action_id":1,"tool":tool,"effect":effect,"arguments":args})).unwrap()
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
        assert!(matches!(ws.execute(&cmd), ActionStatus::Rejected));
        ws.stage_attachment("large", &vec![0; 256 * 1024 + 1])
            .unwrap()
            .publish_new()
            .unwrap();
        let exec = action("workspace.exec", "read", json!({"command":"wc large"}));
        assert!(matches!(ws.execute(&exec), ActionStatus::Rejected));
    }

    #[test]
    fn file_inspection_stays_in_workspace() {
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
        assert!(ws.search("../", "world").is_err());
    }
}
