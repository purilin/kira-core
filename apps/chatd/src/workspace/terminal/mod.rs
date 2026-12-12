//! Virtual terminal. No subprocesses, environment, host paths, or mutable cwd.
//! Keep reads and mutations separate in the catalog, authorizer and outbox.
mod filters;
mod syntax;
#[cfg(test)]
mod tests;
use super::{
    Action, ActionStatus, AtFlags, EffectKind, FileType, Read, ToolSpec, Workspace, components, fs,
    io, json, matches_schema,
};
use std::time::{Duration, Instant};
use syntax::{matches_name, path};
const BYTES: usize = 256 * 1024;
const ROWS: usize = 16384;
const OUTPUT: usize = 4096;
type Result<T> = std::result::Result<T, Error>;
#[derive(Debug)]
enum Error {
    Invalid,
    Unsupported,
    Limit,
    Encoding,
    Io(io::ErrorKind),
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}
impl Error {
    fn code(&self) -> &str {
        match self {
            Self::Invalid => "invalid_command_or_path",
            Self::Unsupported => "unsupported_command",
            Self::Limit => "limit_exceeded",
            Self::Encoding => "invalid_encoding",
            Self::Io(io::ErrorKind::AlreadyExists) => "already_exists",
            Self::Io(io::ErrorKind::NotFound) => "not_found",
            Self::Io(io::ErrorKind::PermissionDenied) => "permission_denied",
            Self::Io(_) => "file_unavailable",
        }
    }
}
impl Workspace {
    pub(crate) const COMMAND: &'static str = "workspace.command"; // pending actions from v34
    pub(crate) const EXEC: &'static str = "workspace.exec";
    pub(crate) const ORGANIZE: &'static str = "workspace.organize";
    pub(crate) const READ_COMMANDS: &'static [&'static str] = &[
        "pwd",
        "ls",
        "tree",
        "find",
        "cat",
        "head",
        "tail",
        "grep",
        "wc",
        "sort",
        "uniq",
        "diff",
        "sha256sum",
    ];
    pub(crate) const WRITE_COMMANDS: &'static [&'static str] = &["mkdir", "touch", "cp", "mv"];

    pub(crate) fn terminal_spec(id: &str) -> ToolSpec {
        let file = json!({"type":"string","minLength":1,"maxLength":1024});
        let (effect, description, usage, properties, required) = match id {
            Self::ORGANIZE => (
                EffectKind::Write,
                "Organize files inside the shared workspace. mkdir or touch creates a new path. cp or mv copies or moves one file to a new path.",
                "Set path to the exact relative destination (including filename). Supply source only for cp and mv. No deletion or overwrite. Wait for success before uploading.",
                json!({"command":{"type":"string","enum":Self::WRITE_COMMANDS},"path":file,"source":file}),
                json!(["command", "path"]),
            ),
            Self::COMMAND => (
                EffectKind::Read,
                "Inspect a file.",
                "Use a relative path.",
                json!({"command":{"type":"string","enum":["wc","head","tail","sha256sum"]},"path":file}),
                json!(["command", "path"]),
            ),
            Self::EXEC => (
                EffectKind::Read,
                "Read-only virtual terminal rooted at the shared workspace. pwd, ls, tree, find DIR -name PATTERN, cat, head/tail -n N, grep [-i] TEXT, wc [-l|-w|-c], sort, uniq, diff FILE FILE, sha256sum.",
                "Pass one command string, e.g. grep '旅行' notes/*.txt | head -n 10 or cat notes.txt | sort | uniq. Up to 5 stages, 256 KiB total, one * in a filename. Quote spaces. No scripts, shell, network, redirection, or parent paths.",
                json!({"command":{"type":"string","minLength":1,"maxLength":2048}}),
                json!(["command"]),
            ),
            _ => unreachable!(),
        };
        ToolSpec {
            id: id.into(),
            category: "files".into(),
            description: description.into(),
            usage: usage.into(),
            effect,
            min_role: None,
            activity_kind: None,
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
            output_schema: json!({"type":"object"}),
        }
    }

    pub(super) fn terminal(&self, action: &Action) -> ActionStatus {
        let id = action.tool.as_deref().unwrap_or_default();
        let spec = Self::terminal_spec(id);
        let Some(args) = action.arguments.as_ref().filter(|v| {
            action.effect == Some(spec.effect) && matches_schema(v, &spec.input_schema)
        }) else {
            return ActionStatus::Rejected;
        };
        let command = args["command"].as_str().unwrap();
        let mut session = Session::new(self);
        let result = match id {
            Self::EXEC => syntax::pipeline(command).and_then(|steps| session.evaluate(&steps)),
            Self::COMMAND => {
                let file = args["path"].as_str().unwrap();
                if !Workspace::valid_destination(file) || file.contains('*') {
                    return ActionStatus::Rejected;
                }
                session.evaluate(&[vec![command.into(), file.into()]])
            }
            Self::ORGANIZE => session.organize(
                command,
                args["path"].as_str().unwrap(),
                args["source"].as_str(),
            ),
            _ => unreachable!(),
        };
        match result {
            Ok(text) => {
                let mut end = text.floor_char_boundary(text.len().min(OUTPUT));
                while end > 0
                    && json!(&text[..end]).to_string().len() > ActionStatus::MAX_RESULT_BYTES - 128
                {
                    end = text.floor_char_boundary(end / 2);
                }
                ActionStatus::checked_output(
                    json!({"stdout":&text[..end],"truncated":end<text.len()}),
                    &spec.output_schema,
                )
            }
            Err(e) => ActionStatus::RejectedWith(json!({"code":e.code()})),
        }
    }
}

struct Session<'a> {
    ws: &'a Workspace,
    deadline: Instant,
    bytes: usize,
    entries: usize,
    files: usize,
}
impl<'a> Session<'a> {
    fn new(ws: &'a Workspace) -> Self {
        Self {
            ws,
            deadline: Instant::now() + Duration::from_secs(2),
            bytes: BYTES,
            entries: 256,
            files: 32,
        }
    }
    fn check(&self) -> Result<()> {
        if Instant::now() >= self.deadline {
            Err(Error::Limit)
        } else {
            Ok(())
        }
    }
    fn load(&mut self, name: &str) -> Result<Vec<u8>> {
        self.check()?;
        self.files = self.files.checked_sub(1).ok_or(Error::Limit)?;
        let (_, fd) = self.ws.open_file(name)?;
        let mut data = Vec::new();
        fd.take(self.bytes as u64 + 1).read_to_end(&mut data)?;
        self.bytes = self.bytes.checked_sub(data.len()).ok_or(Error::Limit)?;
        Ok(data)
    }
    fn entries(&mut self, parent: &str) -> Result<Vec<(String, bool)>> {
        let dir = self.ws.directory(components(parent)?, false)?;
        let mut entries = Vec::new();
        for entry in fs::Dir::read_from(&dir).map_err(io::Error::from)? {
            self.check()?;
            let entry = entry.map_err(io::Error::from)?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if matches!(name, "." | "..") {
                continue;
            }
            self.entries = self.entries.checked_sub(1).ok_or(Error::Limit)?;
            if components(name).is_err() || name.chars().any(char::is_control) {
                continue;
            }
            let Ok(stat) = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let folder = match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => true,
                FileType::RegularFile if stat.st_nlink == 1 => false,
                _ => continue,
            };
            entries.push((name.to_owned(), folder));
        }
        entries.sort();
        Ok(entries)
    }
    fn expand(&mut self, raw: &str) -> Result<Vec<String>> {
        let raw = path(raw)?;
        if !raw.contains('*') {
            return Ok(vec![raw.to_owned()]);
        }
        let (base, pattern) = raw.rsplit_once('/').unwrap_or(("", raw));
        if base.contains('*') || pattern.matches('*').count() != 1 {
            return Err(Error::Invalid);
        }
        let files: Vec<_> = self
            .entries(base)?
            .into_iter()
            .filter(|(name, dir)| !*dir && matches_name(pattern, name))
            .map(|(name, _)| join(base, &name))
            .collect();
        if files.is_empty() {
            return Err(Error::Io(io::ErrorKind::NotFound));
        }
        Ok(files)
    }
    fn walk(&mut self, verb: &str, args: &[&str]) -> Result<String> {
        let (root, pattern) = match args {
            [] => ("", "*"),
            [dir] => (path(dir)?, "*"),
            [dir, "-name", pattern] if verb == "find" && pattern.matches('*').count() <= 1 => {
                (path(dir)?, *pattern)
            }
            _ => return Err(Error::Invalid),
        };
        let mut out = String::new();
        let mut dirs = vec![(root.to_owned(), 0)];
        while let Some((dir, depth)) = dirs.pop() {
            for (name, folder) in self.entries(&dir)? {
                let full = join(&dir, &name);
                if matches_name(pattern, &name) {
                    append(&mut out, if verb == "ls" { &name } else { &full })?;
                    append(&mut out, if folder { "/\n" } else { "\n" })?;
                }
                if folder && verb != "ls" {
                    if depth >= 8 {
                        return Err(Error::Limit);
                    }
                    dirs.push((full, depth + 1));
                }
            }
        }
        Ok(out)
    }
    fn organize(
        &mut self,
        command: &str,
        destination: &str,
        source: Option<&str>,
    ) -> Result<String> {
        let dest = path(destination)?;
        if dest != destination
            || dest.is_empty()
            || dest.contains('*')
            || source.is_some_and(|s| s.contains('*'))
        {
            return Err(Error::Invalid);
        }
        match (command, source) {
            ("mkdir", None) => self.ws.mkdir(dest)?,
            ("touch", None) => self.ws.stage_attachment(dest, &[])?.publish_new()?,
            ("cp", Some(src)) => {
                let data = self.load(path(src)?)?;
                self.check()?;
                self.ws.stage_attachment(dest, &data)?.publish_new()?;
            }
            ("mv", Some(src)) => self.move_new(path(src)?, dest)?,
            _ => return Err(Error::Invalid),
        }
        Ok(dest.to_owned())
    }
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    fn move_new(&self, source: &str, dest: &str) -> Result<()> {
        let (name, _file) = self.ws.open_file(source)?;
        let mut parts = components(source)?;
        parts.pop();
        let from = self.ws.directory(parts, false)?;
        let mut parts = components(dest)?;
        let new_name = parts.pop().ok_or(Error::Invalid)?;
        let to = self.ws.directory(parts, true)?;
        fs::renameat_with(
            &from,
            name.as_str(),
            &to,
            new_name,
            fs::RenameFlags::NOREPLACE,
        )
        .map_err(io::Error::from)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    fn move_new(&self, _: &str, _: &str) -> Result<()> {
        Err(Error::Unsupported)
    }
}
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}
fn append(out: &mut String, s: &str) -> Result<()> {
    if out.len() + s.len() > BYTES {
        return Err(Error::Limit);
    }
    out.push_str(s);
    Ok(())
}
