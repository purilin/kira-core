pub mod stickers;
mod inspect;
mod media;
use base64::{Engine, engine::general_purpose::STANDARD};
use chat_core::{
    catalog::{EffectKind, Scope, ToolSpec, matches_schema},
    turn::{Action, ActionStatus},
};
use sha2::{Digest, Sha256};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, FileType, Mode, OFlags},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{DirBuilder, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::DirBuilderExt,
    path::Path,
};

const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::RDONLY);
const READ_BYTES: usize = 8192;
const PAGE_SIZE: usize = 30;

pub struct Workspace(OwnedFd);

pub struct StagedFile {
    dir: OwnedFd,
    name: String,
    temp: String,
}

impl StagedFile {
    /// Publish a complete file without replacing anything concurrently saved to this path.
    pub fn publish_new(self) -> io::Result<()> {
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        fs::renameat_with(
            &self.dir,
            self.temp.as_str(),
            &self.dir,
            self.name.as_str(),
            fs::RenameFlags::NOREPLACE,
        )?;
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        fs::linkat(
            &self.dir,
            self.temp.as_str(),
            &self.dir,
            self.name.as_str(),
            AtFlags::empty(),
        )?;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::unlinkat(&self.dir, self.temp.as_str(), AtFlags::empty());
    }
}

pub struct DownloadStaging {
    dir: OwnedFd,
    temp: String,
    file: Option<File>,
}

impl DownloadStaging {
    pub fn take_file(&mut self) -> Option<File> {
        self.file.take()
    }

    pub fn put_file(&mut self, file: File) {
        self.file = Some(file);
    }

    pub fn publish_as(&mut self, name: &str) -> io::Result<()> {
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        fs::renameat_with(
            &self.dir,
            self.temp.as_str(),
            &self.dir,
            name,
            fs::RenameFlags::NOREPLACE,
        )?;
        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        fs::linkat(
            &self.dir,
            self.temp.as_str(),
            &self.dir,
            name,
            AtFlags::empty(),
        )?;
        Ok(())
    }
}

impl Drop for DownloadStaging {
    fn drop(&mut self) {
        self.file.take();
        let _ = fs::unlinkat(&self.dir, self.temp.as_str(), AtFlags::empty());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceZone {
    Session,
    Shared,
    Stickers,
}

/// Encodes an arbitrary platform/account/conversation identifier into a safe,
/// collision-free, human-readable single directory segment (`<slug>--<sha256-16>`).
pub fn encode_scope_segment(raw: &str) -> String {
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            slug.push(ch);
        } else if ch == '.' && !slug.is_empty() {
            slug.push('.');
        } else if !slug.ends_with('_') && !slug.is_empty() {
            slug.push('_');
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let slug = slug.trim_matches(|c| matches!(c, '.' | '_' | '-'));
    let slug = slug.strip_prefix("kira-tmp-").unwrap_or(slug);
    let prefix = if slug.is_empty() { "s" } else { slug };
    let digest = Sha256::digest(raw.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("{prefix}--{hex}")
}

pub fn session_prefix(origin: &Scope) -> io::Result<[String; 4]> {
    if origin.client_id.trim().is_empty()
        || origin.client_id.starts_with("host:")
        || origin.account.trim().is_empty()
        || origin.conversation.trim().is_empty()
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok([
        "sessions".to_owned(),
        encode_scope_segment(&origin.client_id),
        encode_scope_segment(&origin.account),
        encode_scope_segment(&origin.conversation),
    ])
}

pub(crate) fn resolve_logical_parts(
    origin: &Scope,
    path: &str,
) -> io::Result<(WorkspaceZone, Vec<String>, Vec<String>)> {
    let parts = components(path)?;
    if parts.first().copied() == Some("sessions") {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if parts.first().copied() == Some("shared") {
        let logical: Vec<String> = parts.into_iter().map(str::to_owned).collect();
        return Ok((WorkspaceZone::Shared, logical.clone(), logical));
    }
    if parts.first().copied() == Some("stickers") {
        let logical: Vec<String> = parts.into_iter().map(str::to_owned).collect();
        return Ok((WorkspaceZone::Stickers, logical.clone(), logical));
    }
    let logical: Vec<String> = parts.into_iter().map(str::to_owned).collect();
    let mut physical = session_prefix(origin)?.to_vec();
    physical.extend(logical.iter().cloned());
    Ok((WorkspaceZone::Session, logical, physical))
}

impl Workspace {
    pub const TARGET: &str = "host:workspace";

    pub fn open(path: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        Ok(Self(fs::open(path, DIRECTORY, Mode::empty())?))
    }

    pub const SAVE_ATTACHMENT: &str = "workspace.save_attachment";

    pub fn save_attachment_spec() -> ToolSpec {
        ToolSpec {
            activity_kind: None,
            id: Self::SAVE_ATTACHMENT.into(), category: "files".into(), effect: EffectKind::Write,
            min_role: None,
            description: "Save the original incoming image or attachment to a file in the shared workspace.".into(),
            usage: "Pass the attachment ID from this conversation or history_search and a new relative file path, including the filename. Parent directories are created. One call transfers the bytes directly. Wait for the result before confirming.".into(),
            input_schema: json!({"type":"object","properties":{"id":{"type":"string","minLength":1,"maxLength":48},
                "path":{"type":"string","minLength":1,"maxLength":1024}},"required":["id","path"],"additionalProperties":false}),
            output_schema: json!({"type":"object"}),
        }
    }

    pub fn sticker_save_spec() -> ToolSpec {
        let mut spec = Self::save_attachment_spec();
        spec.input_schema["properties"]["sticker"] = json!({"type":"string","minLength":1,"maxLength":96,
            "description":"可选。要把这张表情或图片收进表情库复用时填写简短画面、情绪、适用场景关键词（如「白毛猫娘得意眨眼，开心炫耀时用」）。收藏后在当前会话复用。"});
        spec.usage.push_str(" If a reusable sticker or image fits your style, or the user asks to collect it as a sticker, include sticker with a short description and mood tags. Do not collect unrelated personal photos unless the user explicitly asks.");
        spec
    }

    pub const SAVE_STICKER: &str = "workspace.save_sticker";

    pub fn save_workspace_sticker_spec() -> ToolSpec {
        ToolSpec {
            activity_kind: None,
            id: Self::SAVE_STICKER.into(),
            category: "files".into(),
            effect: EffectKind::Write,
            min_role: None,
            description: "将当前会话工作区、共享区或表情库里已有的图片（如 generated/、shared/ 或 stickers/ 中的图片）收藏进表情库以便聊天时通过 sticker_id 发送。".into(),
            usage: "传入工作区中已存在图片的相对路径 path（如 generated/xxx.png 或 stickers/xxx.png）和简短画面、情绪、适用场景关键词 sticker。收藏后可在所有支持表情的会话复用。".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "sticker": {"type": "string", "minLength": 1, "maxLength": 96,
                        "description": "简短画面、情绪、适用场景关键词（如「白毛猫娘得意眨眼，开心炫耀时用」）。"}
                },
                "required": ["path", "sticker"],
                "additionalProperties": false
            }),
            output_schema: json!({"type": "object"}),
        }
    }

    pub const UPLOAD: &str = "workspace.upload";

    pub fn upload_spec() -> ToolSpec {
        ToolSpec {
            activity_kind: None,
            id: Self::UPLOAD.into(), category: "files".into(), effect: EffectKind::Write,
            min_role: None,
            description: "Upload a file from the shared workspace to the current conversation.".into(),
            usage: "Use a relative path. Confirm that a prior write succeeded before uploading the same path.".into(),
            input_schema: json!({"type":"object","properties":{"path":{"type":"string","maxLength":1024}},"required":["path"],"additionalProperties":false}),
            output_schema: json!({"type":"object"}),
        }
    }

    pub fn snapshot(&self, path: &str) -> io::Result<crate::platforms::UploadFile> {
        self.snapshot_bounded::<{ 32 * 1024 * 1024 }>(path)
    }

    pub fn snapshot_bounded<const LIMIT: u64>(
        &self,
        path: &str,
    ) -> io::Result<crate::platforms::UploadFile> {
        let (name, file) = self.open_file(path)?;
        if file.metadata()?.len() > LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(crate::platforms::UploadFile {
            name,
            bytes: bytes.into(),
        })
    }

    pub fn specs() -> Vec<ToolSpec> {
        let path = json!({"type":"string","maxLength":1024});
        let encoding = json!({"type":"string","enum":["utf8","base64"]});
        let spec = |id: &str, description: &str, effect, properties, required| ToolSpec {
            activity_kind: None,
            id: id.into(),
            category: "files".into(),
            description: description.into(),
            usage: "Shared by all Kira conversations. Use a relative path.".into(),
            effect,
            min_role: None,
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
            output_schema: json!({"type":"object"}),
        };
        vec![
            spec(
                "workspace.document",
                "分段读取 PDF、DOCX 或 XLSX 的文字。page 为 PDF 页码或工作表编号，从 1 开始。offset 为字符偏移。",
                EffectKind::Read,
                json!({"path":path,"page":{"type":"integer","minimum":1,"maximum":10000},"offset":{"type":"integer","minimum":0,"maximum":524288}}),
                json!(["path"]),
            ),
            spec(
                "workspace.image",
                "在工作区裁剪、缩小、转换图片，另存为新 PNG/JPEG/WebP。crop 是 [x,y,宽,高]，max_side 是最长边像素。",
                EffectKind::Write,
                json!({"path":path,"destination":path,"max_side":{"type":"integer","minimum":1,"maximum":4096},"crop":{"type":"array","items":{"type":"integer","minimum":0,"maximum":8192},"minItems":4,"maxItems":4}}),
                json!(["path", "destination"]),
            ),
            spec(
                "workspace.search",
                "Search names and text under path (empty for root). Literal, case-insensitive, first 32 KiB per file. Narrow path if truncated.",
                EffectKind::Read,
                json!({"path":path,"query":{"type":"string","minLength":1,"maxLength":128}}),
                json!(["path", "query"]),
            ),
            spec(
                "workspace.list",
                "List files and directories. Use an empty path for the root.",
                EffectKind::Read,
                json!({"path":path,"after":{"type":"string","maxLength":255}}),
                json!(["path"]),
            ),
            spec(
                "workspace.read",
                "Read a page of a file using a byte offset.",
                EffectKind::Read,
                json!({"path":path,"offset":{"type":"integer","minimum":0,"maximum":9007199254740991u64},"encoding":encoding}),
                json!(["path"]),
            ),
            spec(
                "workspace.write",
                "Create a new file (or append UTF-8 text with append=true) and parent directories. Save shared Markdown notes under notes/ and bookmarks (title, source, tags) under collections/. Only request create_only=false for an explicitly authorized replacement.",
                EffectKind::Write,
                json!({"path":path,"data":{"type":"string"},"encoding":encoding,"create_only":{"type":"boolean"},"append":{"type":"boolean"}}),
                json!(["path", "data"]),
            ),
            spec(
                "workspace.edit",
                "Edit an existing UTF-8 text file under notes/ or collections/ by replacing an exact text snippet. Set replace_all=true to replace all occurrences.",
                EffectKind::Write,
                json!({"path":path,"old_text":{"type":"string"},"new_text":{"type":"string"},"replace_all":{"type":"boolean"}}),
                json!(["path", "old_text", "new_text"]),
            ),
            spec(
                "workspace.move",
                "Move or rename a regular file within the shared workspace without overwriting an existing destination. Pass on_conflict='rename' to auto-suffix (-1, -2) if the destination exists. Useful for archiving downloads from download/ into long-term directories like collections/ or notes/.",
                EffectKind::Write,
                json!({"from":path,"to":path,"on_conflict":{"type":"string","enum":["error","rename"]}}),
                json!(["from", "to"]),
            ),
            spec(
                "workspace.archive",
                "Safely archive a mistaken or obsolete regular file into archive/<path> (reversible soft-delete, auto-suffixes on collision).",
                EffectKind::Write,
                json!({"path":path}),
                json!(["path"]),
            ),
            spec(
                "workspace.mkdir",
                "Create a directory and any missing parent directories.",
                EffectKind::Write,
                json!({"path":path}),
                json!(["path"]),
            ),
        ]
    }

    pub fn execute(&self, action: &Action) -> ActionStatus {
        let Some(args) = &action.arguments else {
            return ActionStatus::Rejected;
        };
        let Some(spec) = Self::specs()
            .into_iter()
            .find(|spec| Some(spec.id.as_str()) == action.tool.as_deref())
        else {
            return ActionStatus::Rejected;
        };
        if action.effect.as_ref() != Some(&spec.effect)
            || !matches_schema(args, &spec.input_schema)
        {
            return ActionStatus::Rejected;
        }
        let max_arg_bytes = match spec.id.as_str() {
            "workspace.write" | "workspace.edit" => 64 * 1024,
            _ => 16 * 1024,
        };
        if args.to_string().len() > max_arg_bytes {
            return ActionStatus::RejectedWith(json!({
                "code": "argument_too_large",
                "max_bytes": max_arg_bytes,
            }));
        }
        let Some(origin) = action
            .origin
            .as_ref()
            .filter(|s| !s.client_id.starts_with("host:"))
        else {
            return ActionStatus::RejectedWith(json!({"code": "missing_origin"}));
        };
        let result = match spec.id.as_str() {
            "workspace.move" => {
                let from = args["from"].as_str().expect("validated from");
                let to = args["to"].as_str().expect("validated to");
                let rename = args["on_conflict"].as_str() == Some("rename");
                self.move_file_scoped(origin, from, to, rename)
                    .map(|final_to| json!({"from": from, "to": final_to}))
            }
            _ => {
                let path = args["path"].as_str().expect("validated path");
                match spec.id.as_str() {
                    "workspace.image" => self.edit_image_scoped(origin, path, args),
                    "workspace.document" => return ActionStatus::Rejected,
                    "workspace.search" => {
                        self.search_scoped(origin, path, args["query"].as_str().unwrap())
                    }
                    "workspace.list" => {
                        self.list_scoped(origin, path, args["after"].as_str().unwrap_or_default())
                    }
                    "workspace.mkdir" => self.mkdir_scoped(origin, path).map(|()| json!({})),
                    "workspace.archive" => self
                        .archive_file_scoped(origin, path)
                        .map(|archived_to| json!({"from": path, "to": archived_to})),
                    "workspace.edit" => {
                        let old_text = args["old_text"].as_str().expect("validated old_text");
                        let new_text = args["new_text"].as_str().expect("validated new_text");
                        let replace_all = args["replace_all"] == true;
                        match self.edit_text_scoped(origin, path, old_text, new_text, replace_all) {
                            Ok(replaced) => Ok(json!({"path": path, "replaced": replaced})),
                            Err(code) => return ActionStatus::RejectedWith(json!({"code": code})),
                        }
                    }
                    "workspace.read" => self.read_scoped(
                        origin,
                        path,
                        args["offset"].as_u64().unwrap_or(0),
                        args["encoding"] == "base64",
                    ),
                    "workspace.write" => {
                        let data = args["data"].as_str().expect("validated data");
                        if args["append"] == true {
                            if args["encoding"] == "base64" || args["create_only"] == false {
                                return ActionStatus::RejectedWith(json!({"code": "invalid_arguments"}));
                            } else {
                                self.append_text_scoped(origin, path, data.as_bytes())
                                    .map(|()| json!({}))
                            }
                        } else {
                            let write = |bytes: &[u8]| {
                                if args["create_only"] != false {
                                    self.stage_attachment_scoped(origin, path, bytes)?.publish_new()
                                } else {
                                    self.write_scoped(origin, path, bytes)
                                }
                            };
                            if args["encoding"] == "base64" {
                                STANDARD
                                    .decode(data)
                                    .map_err(io::Error::other)
                                    .and_then(|bytes| write(&bytes))
                            } else {
                                write(data.as_bytes())
                            }
                            .map(|()| json!({}))
                        }
                    }
                    _ => unreachable!(),
                }
            }
        };
        match result {
            Ok(data) => ActionStatus::checked_output(data, &spec.output_schema),
            Err(error) => ActionStatus::RejectedWith(json!({"code": match error.kind() {
                io::ErrorKind::AlreadyExists => "already_exists",
                io::ErrorKind::NotFound => "not_found",
                io::ErrorKind::InvalidData => "invalid_encoding",
                io::ErrorKind::InvalidInput => "invalid_path",
                io::ErrorKind::PermissionDenied => "permission_denied",
                _ => "file_operation_failed",
            }})),
        }
    }

    pub fn list(&self, path: &str, after: &str) -> io::Result<Value> {
        let dir = self.directory(components(path)?, false)?;
        let mut entries = BTreeSet::new();
        for entry in fs::Dir::read_from(&dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if name <= after || matches!(name, "." | "..") || name.starts_with(".kira-tmp-") {
                continue;
            }
            let stat = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let kind = match FileType::from_raw_mode(stat.st_mode) {
                FileType::RegularFile => "file",
                FileType::Directory => "directory",
                _ => continue,
            };
            let size_bytes = if kind == "file" {
                Some(stat.st_size.max(0) as u64)
            } else {
                None
            };
            let modified_at = stat.st_mtime.max(0) as u64;
            entries.insert((name.to_owned(), kind, size_bytes, modified_at));
            if entries.len() > PAGE_SIZE + 1 {
                entries.pop_last();
            }
        }
        let mut page = Vec::new();
        let mut cursor = None;
        for (name, kind, size_bytes, modified_at) in entries.iter().take(PAGE_SIZE) {
            let mut item = json!({"name": name, "kind": kind, "modified_at": modified_at});
            if let Some(size) = size_bytes {
                item["size_bytes"] = json!(size);
            }
            page.push(item);
            cursor = Some(name);
        }
        Ok(json!({"entries":page,"next_after":cursor.filter(|_| entries.len() > PAGE_SIZE)}))
    }

    fn mkdir(&self, path: &str) -> io::Result<()> {
        self.directory(components(path)?, true)?;
        Ok(())
    }

    pub fn read(&self, path: &str, offset: u64, binary: bool) -> io::Result<Value> {
        let (_, mut file) = self.open_file(path)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        file.take(READ_BYTES as u64 + 1).read_to_end(&mut data)?;
        let eof = data.len() <= READ_BYTES;
        data.truncate(READ_BYTES);
        let content = if binary {
            STANDARD.encode(&data)
        } else {
            match std::str::from_utf8(&data) {
                Ok(text) => text.to_owned(),
                Err(error) if !eof && error.error_len().is_none() => {
                    data.truncate(error.valid_up_to());
                    String::from_utf8(data.clone()).expect("valid UTF-8 prefix")
                }
                Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            }
        };
        Ok(json!({"data":content,"next_offset":offset + data.len() as u64,"eof":eof}))
    }

    pub fn open_file(&self, path: &str) -> io::Result<(String, File)> {
        let mut parts = components(path)?;
        let name = parts.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = self.directory(parts, false)?;
        let file = fs::openat(
            &dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        let stat = fs::fstat(&file)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((name.to_owned(), File::from(file)))
    }

    pub fn write(&self, path: &str, data: &[u8]) -> io::Result<()> {
        let staged = self.stage(path, data, false)?;
        fs::renameat(
            &staged.dir,
            staged.temp.as_str(),
            &staged.dir,
            staged.name.as_str(),
        )?;
        Ok(())
    }

    pub fn valid_destination(path: &str) -> bool {
        components(path).is_ok_and(|parts| !parts.is_empty())
    }

    pub fn stage_attachment(&self, path: &str, bytes: &[u8]) -> io::Result<StagedFile> {
        self.stage(path, bytes, true)
    }

    fn stage(&self, path: &str, data: &[u8], new_file: bool) -> io::Result<StagedFile> {
        let mut parts = components(path)?;
        let name = parts.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = self.directory(parts, true)?;
        match fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) if new_file => return Err(io::ErrorKind::AlreadyExists.into()),
            Ok(stat)
                if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                    && stat.st_nlink == 1 => {}
            Err(rustix::io::Errno::NOENT) => {}
            Ok(_) => return Err(io::ErrorKind::PermissionDenied.into()),
            Err(error) => return Err(error.into()),
        }
        let temp = format!(".kira-tmp-{}", uuid::Uuid::new_v4());
        let fd = fs::openat(
            &dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        let staged = StagedFile {
            dir,
            name: name.to_owned(),
            temp,
        };
        let mut file = File::from(fd);
        file.write_all(data)?;
        file.sync_all()?;
        Ok(staged)
    }

    pub fn begin_download(&self, filename: &str) -> io::Result<DownloadStaging> {
        let parts = components(filename)?;
        if parts.len() != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = self.directory(vec!["download"], true)?;
        let temp = format!(".kira-tmp-{}", uuid::Uuid::new_v4());
        let fd = fs::openat(
            &dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        Ok(DownloadStaging {
            dir,
            temp,
            file: Some(File::from(fd)),
        })
    }

    pub fn prune_downloads(&self, ttl: std::time::Duration) -> io::Result<usize> {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let cutoff = now_secs.saturating_sub(ttl.as_secs());
        let tmp_cutoff = now_secs.saturating_sub(ttl.as_secs().max(3600));
        let mut removed = 0usize;
        // 1. Legacy root download/
        match fs::openat(&self.0, "download", DIRECTORY, Mode::empty()) {
            Ok(dir) => removed += prune_dir_older_than(&dir, cutoff, tmp_cutoff, 0)?,
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        // 2. Per-session sessions/<client>/<account>/<conversation>/download/
        let sessions_dir = match fs::openat(&self.0, "sessions", DIRECTORY, Mode::empty()) {
            Ok(dir) => dir,
            Err(rustix::io::Errno::NOENT) => return Ok(removed),
            Err(error) => return Err(error.into()),
        };
        let read_subdirs = |parent: &OwnedFd| -> Vec<OwnedFd> {
            let Ok(iter) = fs::Dir::read_from(parent) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for entry in iter.flatten() {
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                if matches!(name, "." | "..") || name.starts_with(".kira-tmp-") {
                    continue;
                }
                if let Ok(sub) = fs::openat(parent, name, DIRECTORY, Mode::empty()) {
                    out.push(sub);
                }
            }
            out
        };
        for client_dir in read_subdirs(&sessions_dir) {
            for account_dir in read_subdirs(&client_dir) {
                for conv_dir in read_subdirs(&account_dir) {
                    if let Ok(dl_dir) = fs::openat(&conv_dir, "download", DIRECTORY, Mode::empty()) {
                        removed += prune_dir_older_than(&dl_dir, cutoff, tmp_cutoff, 0)?;
                    }
                }
            }
        }
        Ok(removed)
    }

    pub fn move_file(&self, from: &str, to: &str) -> io::Result<()> {
        self.move_file_with_conflict(from, to, false).map(|_| ())
    }

    pub fn move_file_with_conflict(
        &self,
        from: &str,
        to: &str,
        rename_on_conflict: bool,
    ) -> io::Result<String> {
        let mut src_parts = components(from)?;
        let mut dst_parts = components(to)?;
        if src_parts.is_empty() || dst_parts.is_empty() || src_parts == dst_parts {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let src_name = src_parts.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let dst_name = dst_parts.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let src_dir = self.directory(src_parts, false)?;
        let stat = fs::statat(&src_dir, src_name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let dst_dir = self.directory(dst_parts.clone(), true)?;
        let final_name = rename_noreplace(&src_dir, src_name, &dst_dir, dst_name, rename_on_conflict)?;
        let mut final_parts: Vec<String> = dst_parts.into_iter().map(str::to_owned).collect();
        final_parts.push(final_name);
        Ok(final_parts.join("/"))
    }

    pub fn append_text(&self, path: &str, data: &[u8]) -> io::Result<()> {
        let mut parts = components(path)?;
        let name = parts.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let dir = self.directory(parts, true)?;
        let fd = fs::openat(
            &dir,
            name,
            OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        let stat = fs::fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut file = File::from(fd);
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    }

    pub fn archive_note(&self, path: &str) -> io::Result<()> {
        self.archive_file(path).map(|_| ())
    }

    pub fn archive_file(&self, path: &str) -> io::Result<String> {
        let mut parts = components(path)?;
        if parts.is_empty() || parts[0] == "archive" || parts[0] == "stickers" {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let archive_insert_idx = if parts[0] == "shared" {
            if parts.len() < 2 || parts[1] == "archive" {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            1
        } else if parts[0] == "sessions" {
            if parts.len() < 5 || parts[4] == "archive" {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            4
        } else {
            0
        };
        let name = parts.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let source = self.directory(parts.clone(), false)?;
        let stat = fs::statat(&source, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        parts.insert(archive_insert_idx, "archive");
        let archive = self.directory(parts.clone(), true)?;
        let final_name = rename_noreplace(&source, name, &archive, name, true)?;
        let mut final_parts: Vec<String> = parts.into_iter().map(str::to_owned).collect();
        final_parts.push(final_name);
        Ok(final_parts.join("/"))
    }

    pub fn edit_text(
        &self,
        path: &str,
        old_text: &str,
        new_text: &str,
        replace_all: bool,
    ) -> Result<usize, &'static str> {
        if old_text.is_empty() {
            return Err("invalid_arguments");
        }
        let parts = components(path).map_err(|_| "invalid_path")?;
        if parts.len() < 2 || !matches!(parts[0], "notes" | "collections") {
            return Err("permission_denied");
        }
        let mut parent = parts.clone();
        let name = parent.pop().ok_or("invalid_path")?;
        let dir = self.directory(parent, false).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "not_found"
            } else {
                "file_operation_failed"
            }
        })?;
        let fd = fs::openat(&dir, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty()).map_err(|e| {
            if e == rustix::io::Errno::NOENT {
                "not_found"
            } else if e == rustix::io::Errno::LOOP {
                "permission_denied"
            } else {
                "file_operation_failed"
            }
        })?;
        let stat = fs::fstat(&fd).map_err(|_| "file_operation_failed")?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err("permission_denied");
        }
        if stat.st_size < 0 || stat.st_size > 512 * 1024 {
            return Err("file_too_large");
        }
        let mut raw = Vec::new();
        File::from(fd)
            .read_to_end(&mut raw)
            .map_err(|_| "file_operation_failed")?;
        let content = String::from_utf8(raw).map_err(|_| "invalid_encoding")?;
        let matches = content.matches(old_text).count();
        if matches == 0 {
            return Err("text_not_found");
        }
        if matches > 1 && !replace_all {
            return Err("multiple_matches");
        }
        let replaced = if replace_all { matches } else { 1 };
        let removed_bytes = replaced
            .checked_mul(old_text.len())
            .ok_or("file_too_large")?;
        let added_bytes = replaced
            .checked_mul(new_text.len())
            .ok_or("file_too_large")?;
        let final_len = content
            .len()
            .checked_sub(removed_bytes)
            .and_then(|v| v.checked_add(added_bytes))
            .ok_or("file_too_large")?;
        if final_len > 512 * 1024 {
            return Err("file_too_large");
        }
        let updated = if replace_all {
            content.replace(old_text, new_text)
        } else {
            content.replacen(old_text, new_text, 1)
        };
        self.write(path, updated.as_bytes())
            .map_err(|_| "file_operation_failed")?;
        Ok(replaced)
    }

    pub fn is_shared_path(path: &str) -> bool {
        components(path).is_ok_and(|p| p.first().copied() == Some("shared"))
    }

    pub fn is_stickers_path(path: &str) -> bool {
        components(path).is_ok_and(|p| p.first().copied() == Some("stickers"))
    }

    pub fn is_sessions_path(path: &str) -> bool {
        components(path).is_ok_and(|p| p.first().copied() == Some("sessions"))
    }

    pub fn resolve_physical(&self, origin: &Scope, path: &str) -> io::Result<String> {
        let (_, _, physical) = resolve_logical_parts(origin, path)?;
        Ok(physical.join("/"))
    }

    /// Safely migrates legacy root directories (`notes`, `collections`, `generated`, `archive`)
    /// into `shared/` on startup without overwriting existing targets or following symlinks.
    pub fn migrate_legacy_root_to_shared(&self) -> io::Result<()> {
        for legacy in ["notes", "collections", "generated", "archive"] {
            let stat = match fs::statat(&self.0, legacy, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(rustix::io::Errno::NOENT) => continue,
                Err(err) => return Err(err.into()),
            };
            if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
                continue;
            }
            match fs::mkdirat(&self.0, "shared", Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(err) => return Err(err.into()),
            }
            let shared_dir = fs::openat(&self.0, "shared", DIRECTORY, Mode::empty())?;
            #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
            let res = fs::renameat_with(
                &self.0,
                legacy,
                &shared_dir,
                legacy,
                fs::RenameFlags::NOREPLACE,
            );
            #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
            let res = match fs::statat(&shared_dir, legacy, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => Err(rustix::io::Errno::EXIST),
                Err(rustix::io::Errno::NOENT) => fs::renameat(&self.0, legacy, &shared_dir, legacy),
                Err(err) => Err(err),
            };
            if let Err(err) = res
                && err != rustix::io::Errno::EXIST
                && err != rustix::io::Errno::NOTEMPTY
            {
                tracing::warn!(event = "workspace.legacy_migration_skipped", dir = legacy, error = %err);
            }
        }
        Ok(())
    }

    /// Reads a sticker file by stored path, falling back to `shared/<path>` for legacy root paths
    /// migrated into `shared/` on upgrade.
    pub fn snapshot_sticker<const LIMIT: u64>(
        &self,
        path: &str,
    ) -> io::Result<crate::platforms::UploadFile> {
        match self.snapshot_bounded::<LIMIT>(path) {
            Ok(file) => Ok(file),
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    && !Self::is_shared_path(path)
                    && !Self::is_sessions_path(path)
                    && !Self::is_stickers_path(path) =>
            {
                let fallback = format!("shared/{path}");
                self.snapshot_bounded::<LIMIT>(&fallback)
            }
            Err(err) => Err(err),
        }
    }

    /// Materializes a validated sticker into the global content-addressed `stickers/<digest>.<ext>` store.
    pub fn materialize_sticker(&self, bytes: &[u8], digest: &str, ext: &str) -> io::Result<String> {
        if digest.is_empty()
            || digest.len() > 128
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let ext = match ext.as_str() {
            "png" | "webp" | "jpg" | "jpeg" | "gif" => ext,
            _ => "png".to_owned(),
        };
        let path = format!("stickers/{digest}.{ext}");
        match self.stage_attachment(&path, bytes).and_then(|s| s.publish_new()) {
            Ok(()) => Ok(path),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(path),
            Err(err) => Err(err),
        }
    }

    pub fn snapshot_scoped(&self, origin: &Scope, path: &str) -> io::Result<crate::platforms::UploadFile> {
        let physical = self.resolve_physical(origin, path)?;
        self.snapshot(&physical)
    }

    pub fn snapshot_bounded_scoped<const LIMIT: u64>(
        &self,
        origin: &Scope,
        path: &str,
    ) -> io::Result<crate::platforms::UploadFile> {
        let physical = self.resolve_physical(origin, path)?;
        self.snapshot_bounded::<LIMIT>(&physical)
    }

    pub fn list_scoped(&self, origin: &Scope, path: &str, after: &str) -> io::Result<Value> {
        let (zone, logical, physical) = resolve_logical_parts(origin, path)?;
        let is_session_root = zone == WorkspaceZone::Session && logical.is_empty();
        let mut entries = BTreeSet::new();
        let refs: Vec<&str> = physical.iter().map(String::as_str).collect();
        match self.directory(refs, false) {
            Ok(dir) => {
                for entry in fs::Dir::read_from(&dir)? {
                    let entry = entry?;
                    let Ok(name) = entry.file_name().to_str() else {
                        continue;
                    };
                    if name <= after
                        || matches!(name, "." | "..")
                        || name.starts_with(".kira-tmp-")
                    {
                        continue;
                    }
                    let stat = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
                    let kind = match FileType::from_raw_mode(stat.st_mode) {
                        FileType::RegularFile => "file",
                        FileType::Directory => "directory",
                        _ => continue,
                    };
                    let size_bytes = if kind == "file" {
                        Some(stat.st_size.max(0) as u64)
                    } else {
                        None
                    };
                    let modified_at = stat.st_mtime.max(0) as u64;
                    entries.insert((name.to_owned(), kind, size_bytes, modified_at));
                    if entries.len() > PAGE_SIZE + 1 {
                        entries.pop_last();
                    }
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    && (is_session_root
                        || (zone == WorkspaceZone::Shared && logical.len() == 1)
                        || (zone == WorkspaceZone::Stickers && logical.len() == 1)) => {}
            Err(err) => return Err(err),
        }
        if is_session_root {
            for virt in ["shared", "stickers"] {
                if virt > after && !entries.iter().any(|(n, _, _, _)| n == virt) {
                    let modified_at = fs::statat(&self.0, virt, AtFlags::SYMLINK_NOFOLLOW)
                        .ok()
                        .map(|s| s.st_mtime.max(0) as u64)
                        .unwrap_or(0);
                    entries.insert((virt.to_owned(), "directory", None, modified_at));
                    if entries.len() > PAGE_SIZE + 1 {
                        entries.pop_last();
                    }
                }
            }
        }
        let mut page = Vec::new();
        let mut cursor = None;
        for (name, kind, size_bytes, modified_at) in entries.iter().take(PAGE_SIZE) {
            let mut item = json!({"name": name, "kind": kind, "modified_at": modified_at});
            if let Some(size) = size_bytes {
                item["size_bytes"] = json!(size);
            }
            page.push(item);
            cursor = Some(name);
        }
        Ok(json!({"entries":page,"next_after":cursor.filter(|_| entries.len() > PAGE_SIZE)}))
    }

    pub fn read_scoped(
        &self,
        origin: &Scope,
        path: &str,
        offset: u64,
        binary: bool,
    ) -> io::Result<Value> {
        let physical = self.resolve_physical(origin, path)?;
        self.read(&physical, offset, binary)
    }

    pub fn write_scoped(&self, origin: &Scope, path: &str, data: &[u8]) -> io::Result<()> {
        let physical = self.resolve_physical(origin, path)?;
        self.write(&physical, data)
    }

    pub fn stage_attachment_scoped(
        &self,
        origin: &Scope,
        path: &str,
        bytes: &[u8],
    ) -> io::Result<StagedFile> {
        let physical = self.resolve_physical(origin, path)?;
        self.stage_attachment(&physical, bytes)
    }

    pub fn append_text_scoped(&self, origin: &Scope, path: &str, data: &[u8]) -> io::Result<()> {
        let physical = self.resolve_physical(origin, path)?;
        self.append_text(&physical, data)
    }

    pub fn mkdir_scoped(&self, origin: &Scope, path: &str) -> io::Result<()> {
        let physical = self.resolve_physical(origin, path)?;
        self.mkdir(&physical)
    }

    pub fn begin_download_scoped(
        &self,
        origin: &Scope,
        filename: &str,
    ) -> io::Result<DownloadStaging> {
        let parts = components(filename)?;
        if parts.len() != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut dir_parts = session_prefix(origin)?.to_vec();
        dir_parts.push("download".to_owned());
        let refs: Vec<&str> = dir_parts.iter().map(String::as_str).collect();
        let dir = self.directory(refs, true)?;
        let temp = format!(".kira-tmp-{}", uuid::Uuid::new_v4());
        let fd = fs::openat(
            &dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        Ok(DownloadStaging {
            dir,
            temp,
            file: Some(File::from(fd)),
        })
    }

    pub fn move_file_scoped(
        &self,
        origin: &Scope,
        from: &str,
        to: &str,
        rename_on_conflict: bool,
    ) -> io::Result<String> {
        let (_, src_logical, mut src_physical) = resolve_logical_parts(origin, from)?;
        let (_, mut dst_logical, mut dst_physical) = resolve_logical_parts(origin, to)?;
        if src_logical.is_empty() || dst_logical.is_empty() || src_physical == dst_physical {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let src_name = src_physical.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let dst_name = dst_physical.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let src_refs: Vec<&str> = src_physical.iter().map(String::as_str).collect();
        let dst_refs: Vec<&str> = dst_physical.iter().map(String::as_str).collect();
        let src_dir = self.directory(src_refs, false)?;
        let stat = fs::statat(&src_dir, src_name.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let dst_dir = self.directory(dst_refs, true)?;
        let final_name = rename_noreplace(
            &src_dir,
            src_name.as_str(),
            &dst_dir,
            dst_name.as_str(),
            rename_on_conflict,
        )?;
        dst_logical.pop();
        dst_logical.push(final_name);
        Ok(dst_logical.join("/"))
    }

    pub fn archive_file_scoped(&self, origin: &Scope, path: &str) -> io::Result<String> {
        let (zone, logical, mut physical) = resolve_logical_parts(origin, path)?;
        if zone == WorkspaceZone::Stickers {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let (archive_logical_prefix, archive_physical_dir) = match zone {
            WorkspaceZone::Session => {
                if logical.is_empty() || logical[0] == "archive" {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                let mut lp = vec!["archive".to_owned()];
                lp.extend(logical[..logical.len() - 1].iter().cloned());
                let mut pp = session_prefix(origin)?.to_vec();
                pp.extend(lp.iter().cloned());
                (lp, pp)
            }
            WorkspaceZone::Shared => {
                if logical.len() < 2 || logical[1] == "archive" {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                let mut lp = vec!["shared".to_owned(), "archive".to_owned()];
                lp.extend(logical[1..logical.len() - 1].iter().cloned());
                (lp.clone(), lp)
            }
            WorkspaceZone::Stickers => unreachable!(),
        };
        let name = physical.pop().ok_or(io::ErrorKind::InvalidInput)?;
        let src_refs: Vec<&str> = physical.iter().map(String::as_str).collect();
        let source = self.directory(src_refs, false)?;
        let stat = fs::statat(&source, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let dst_refs: Vec<&str> = archive_physical_dir.iter().map(String::as_str).collect();
        let archive = self.directory(dst_refs, true)?;
        let final_name = rename_noreplace(&source, name.as_str(), &archive, name.as_str(), true)?;
        let mut final_logical = archive_logical_prefix;
        final_logical.push(final_name);
        Ok(final_logical.join("/"))
    }

    pub fn edit_text_scoped(
        &self,
        origin: &Scope,
        path: &str,
        old_text: &str,
        new_text: &str,
        replace_all: bool,
    ) -> Result<usize, &'static str> {
        if old_text.is_empty() {
            return Err("invalid_arguments");
        }
        let (zone, logical, physical) = resolve_logical_parts(origin, path).map_err(|e| {
            if e.kind() == io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "invalid_path"
            }
        })?;
        match zone {
            WorkspaceZone::Session => {
                if logical.len() < 2 || !matches!(logical[0].as_str(), "notes" | "collections") {
                    return Err("permission_denied");
                }
            }
            WorkspaceZone::Shared => {
                if logical.len() < 2 || logical[1] == "archive" {
                    return Err("permission_denied");
                }
            }
            WorkspaceZone::Stickers => return Err("permission_denied"),
        }
        self.edit_text_physical(&physical.join("/"), old_text, new_text, replace_all)
    }

    fn edit_text_physical(
        &self,
        physical_path: &str,
        old_text: &str,
        new_text: &str,
        replace_all: bool,
    ) -> Result<usize, &'static str> {
        let parts = components(physical_path).map_err(|_| "invalid_path")?;
        let mut parent = parts.clone();
        let name = parent.pop().ok_or("invalid_path")?;
        let dir = self.directory(parent, false).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "not_found"
            } else {
                "file_operation_failed"
            }
        })?;
        let fd = fs::openat(
            &dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| {
            if e == rustix::io::Errno::NOENT {
                "not_found"
            } else if e == rustix::io::Errno::LOOP {
                "permission_denied"
            } else {
                "file_operation_failed"
            }
        })?;
        let stat = fs::fstat(&fd).map_err(|_| "file_operation_failed")?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err("permission_denied");
        }
        if stat.st_size < 0 || stat.st_size > 512 * 1024 {
            return Err("file_too_large");
        }
        let mut raw = Vec::new();
        File::from(fd)
            .read_to_end(&mut raw)
            .map_err(|_| "file_operation_failed")?;
        let content = String::from_utf8(raw).map_err(|_| "invalid_encoding")?;
        let matches = content.matches(old_text).count();
        if matches == 0 {
            return Err("text_not_found");
        }
        if matches > 1 && !replace_all {
            return Err("multiple_matches");
        }
        let replaced = if replace_all { matches } else { 1 };
        let removed_bytes = replaced
            .checked_mul(old_text.len())
            .ok_or("file_too_large")?;
        let added_bytes = replaced
            .checked_mul(new_text.len())
            .ok_or("file_too_large")?;
        let final_len = content
            .len()
            .checked_sub(removed_bytes)
            .and_then(|v| v.checked_add(added_bytes))
            .ok_or("file_too_large")?;
        if final_len > 512 * 1024 {
            return Err("file_too_large");
        }
        let updated = if replace_all {
            content.replace(old_text, new_text)
        } else {
            content.replacen(old_text, new_text, 1)
        };
        self.write(physical_path, updated.as_bytes())
            .map_err(|_| "file_operation_failed")?;
        Ok(replaced)
    }

    fn directory(&self, parts: Vec<&str>, create: bool) -> io::Result<OwnedFd> {
        let mut dir = fs::openat(&self.0, ".", DIRECTORY, Mode::empty())?;
        for part in parts {
            if create {
                match fs::mkdirat(&dir, part, Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            dir = fs::openat(&dir, part, DIRECTORY, Mode::empty())?;
        }
        Ok(dir)
    }
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => (stem, ext),
        _ => (name, ""),
    }
}

fn rename_noreplace(
    src_dir: &OwnedFd,
    src_name: &str,
    dst_dir: &OwnedFd,
    dst_name: &str,
    rename_on_conflict: bool,
) -> io::Result<String> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        match fs::renameat_with(src_dir, src_name, dst_dir, dst_name, fs::RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(dst_name.to_owned()),
            Err(rustix::io::Errno::EXIST) if rename_on_conflict => {}
            Err(err) => return Err(err.into()),
        }
        let (stem, ext) = split_stem_ext(dst_name);
        for n in 1..=99u32 {
            let candidate = if ext.is_empty() {
                format!("{stem}-{n}")
            } else {
                format!("{stem}-{n}.{ext}")
            };
            match fs::renameat_with(
                src_dir,
                src_name,
                dst_dir,
                &candidate,
                fs::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return Ok(candidate),
                Err(rustix::io::Errno::EXIST) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        let _ = (src_dir, src_name, dst_dir, dst_name, rename_on_conflict);
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn prune_dir_older_than(
    dir: &OwnedFd,
    cutoff_secs: u64,
    tmp_cutoff_secs: u64,
    depth: usize,
) -> io::Result<usize> {
    if depth > 8 {
        return Ok(0);
    }
    let mut removed = 0usize;
    let iter_fd = fs::openat(dir, ".", DIRECTORY, Mode::empty())?;
    for entry in fs::Dir::read_from(&iter_fd)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if matches!(name, "." | "..") {
            continue;
        }
        let Ok(stat) = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => {
                let effective_cutoff = if name.starts_with(".kira-tmp-") {
                    tmp_cutoff_secs
                } else {
                    cutoff_secs
                };
                if (stat.st_mtime.max(0) as u64) <= effective_cutoff
                    && fs::unlinkat(dir, name, AtFlags::empty()).is_ok()
                {
                    removed += 1;
                }
            }
            FileType::Directory => {
                if let Ok(sub) = fs::openat(dir, name, DIRECTORY, Mode::empty()) {
                    removed += prune_dir_older_than(&sub, cutoff_secs, tmp_cutoff_secs, depth + 1)?;
                    let _ = fs::unlinkat(dir, name, AtFlags::REMOVEDIR);
                }
            }
            _ => {}
        }
    }
    Ok(removed)
}

fn components(path: &str) -> io::Result<Vec<&str>> {
    if path.is_empty() || path == "." {
        return Ok(Vec::new());
    }
    let parts: Vec<_> = path.split('/').collect();
    if path.len() > 1024
        || parts.iter().any(|part| {
            part.is_empty()
                || part.len() > 255
                || matches!(*part, "." | "..")
                || part.starts_with(".kira-tmp-")
                || part.contains(['\\', '\0'])
        })
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn competing_attachment_saves_publish_one_complete_file() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let first = workspace
            .stage_attachment("nested/image.bin", &[0, 255])
            .unwrap();
        let second = workspace
            .stage_attachment("nested/image.bin", b"other")
            .unwrap();
        first.publish_new().unwrap();
        assert_eq!(
            second.publish_new().unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            std::fs::read(dir.path().join("nested/image.bin")).unwrap(),
            [0, 255]
        );
        assert_eq!(
            std::fs::read_dir(dir.path().join("nested"))
                .unwrap()
                .count(),
            1
        );
        assert!(workspace.stage_attachment("../escape", b"").is_err());
    }

    #[test]
    fn shared_files_survive_reopening_and_stay_inside_the_root() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("workspace");
        let workspace = Workspace::open(&path).unwrap();
        workspace.mkdir("notes/nested").unwrap();
        let data = format!("{}中文", "a".repeat(READ_BYTES - 1));
        workspace.write("notes/计划.txt", data.as_bytes()).unwrap();

        let reopened = Workspace::open(&path).unwrap();
        let first = reopened.read("notes/计划.txt", 0, false).unwrap();
        assert_eq!(first["next_offset"], READ_BYTES - 1);
        assert_eq!(first["eof"], false);
        let second = reopened.read("notes/计划.txt", (READ_BYTES - 1) as u64, false).unwrap();
        assert_eq!(second["data"], "中文");
        assert_eq!(second["eof"], true);

        reopened.write("notes/bin", &[0, 255]).unwrap();
        assert_eq!(
            workspace.read("notes/bin", 0, true).unwrap()["data"],
            "AP8="
        );
        assert_eq!(
            workspace.list("notes", "").unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            3
        );

        std::fs::write(temp.path().join("secret"), b"private").unwrap();
        symlink(temp.path(), path.join("outside")).unwrap();
        symlink(temp.path().join("secret"), path.join("link")).unwrap();
        std::fs::hard_link(temp.path().join("secret"), path.join("hardlink")).unwrap();
        assert!(workspace.read("../secret", 0, false).is_err());
        assert!(workspace.read("outside/secret", 0, false).is_err());
        assert!(workspace.read("hardlink", 0, false).is_err());
        assert!(workspace.write("link", b"replacement").is_err());
        assert_eq!(
            std::fs::read(temp.path().join("secret")).unwrap(),
            b"private"
        );
    }

    #[test]
    fn move_append_list_metadata_and_prune_downloads_work_safely() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();

        // Append creates or extends UTF-8 text files.
        workspace.append_text("notes/log.md", b"line1\n").unwrap();
        workspace.append_text("notes/log.md", b"line2\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes/log.md")).unwrap(),
            "line1\nline2\n"
        );

        // List returns size_bytes and modified_at.
        let listed = workspace.list("notes", "").unwrap();
        let entry = &listed["entries"][0];
        assert_eq!(entry["name"], "log.md");
        assert_eq!(entry["size_bytes"], 12);
        assert!(entry["modified_at"].as_u64().unwrap_or(0) > 0);

        // Stage a download, move it to collections/, and verify NOREPLACE.
        let mut staged = workspace.begin_download("guide.pdf").unwrap();
        staged.take_file().unwrap().write_all(b"%PDF-1.7").unwrap();
        staged.publish_as("guide.pdf").unwrap();
        workspace
            .move_file("download/guide.pdf", "collections/guide.pdf")
            .unwrap();
        assert!(!dir.path().join("download/guide.pdf").exists());
        assert_eq!(
            std::fs::read(dir.path().join("collections/guide.pdf")).unwrap(),
            b"%PDF-1.7"
        );
        workspace.append_text("download/dup.txt", b"x").unwrap();
        assert_eq!(
            workspace
                .move_file("download/dup.txt", "collections/guide.pdf")
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(workspace.move_file("download/dup.txt", "download/dup.txt").is_err());

        // Symlink move must be rejected.
        symlink(
            dir.path().join("collections/guide.pdf"),
            dir.path().join("download/link.pdf"),
        )
        .unwrap();
        assert!(
            workspace
                .move_file("download/link.pdf", "collections/link.pdf")
                .is_err()
        );

        // Prune with zero TTL removes regular files under download/ (leaves symlinks & tmp files alone).
        let _inflight = workspace.begin_download("inflight.txt").unwrap();
        let removed = workspace
            .prune_downloads(std::time::Duration::from_secs(0))
            .unwrap();
        assert_eq!(removed, 1);
        assert!(!dir.path().join("download/dup.txt").exists());
        assert!(dir.path().join("download/link.pdf").symlink_metadata().is_ok());
    }

    #[test]
    fn edit_archive_and_move_rename_work_safely() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();

        // edit_text replaces exact substring in notes/ and rejects non-unique without replace_all.
        workspace
            .append_text("notes/todo.md", b"- item a
- item a
")
            .unwrap();
        assert_eq!(
            workspace
                .edit_text("notes/todo.md", "item a", "item b", false)
                .unwrap_err(),
            "multiple_matches"
        );
        let replaced = workspace
            .edit_text("notes/todo.md", "item a", "item b", true)
            .unwrap();
        assert_eq!(replaced, 2);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("notes/todo.md")).unwrap(),
            "- item b
- item b
"
        );
        // edit_text rejects download/ root.
        workspace.append_text("download/raw.txt", b"hello").unwrap();
        assert_eq!(
            workspace
                .edit_text("download/raw.txt", "hello", "world", false)
                .unwrap_err(),
            "permission_denied"
        );

        // archive_file moves into archive/ and auto-suffixes on collision.
        let archived1 = workspace.archive_file("notes/todo.md").unwrap();
        assert_eq!(archived1, "archive/notes/todo.md");
        assert!(!dir.path().join("notes/todo.md").exists());
        workspace.append_text("notes/todo.md", b"v2").unwrap();
        let archived2 = workspace.archive_file("notes/todo.md").unwrap();
        assert_eq!(archived2, "archive/notes/todo-1.md");
        // Cannot archive something already in archive/.
        assert!(workspace.archive_file("archive/notes/todo.md").is_err());

        // move_file_with_rename auto-suffixes when target exists.
        workspace.append_text("download/a.txt", b"first").unwrap();
        workspace.append_text("download/b.txt", b"second").unwrap();
        let moved1 = workspace
            .move_file_with_conflict("download/a.txt", "collections/doc.txt", true)
            .unwrap();
        assert_eq!(moved1, "collections/doc.txt");
        let moved2 = workspace
            .move_file_with_conflict("download/b.txt", "collections/doc.txt", true)
            .unwrap();
        assert_eq!(moved2, "collections/doc-1.txt");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("collections/doc-1.txt")).unwrap(),
            "second"
        );
    }

    #[test]
    fn session_isolation_shared_zone_stickers_and_scoped_prune_work() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let scope_a = Scope {
            client_id: "qq".into(),
            account: "bot1".into(),
            conversation: "dm:alice/1".into(),
        };
        let scope_b = Scope {
            client_id: "qq".into(),
            account: "bot1".into(),
            conversation: "group:999".into(),
        };

        // Empty session list still injects virtual shared/ and stickers/ directories.
        let root_a = workspace.list_scoped(&scope_a, "", "").unwrap();
        let names: Vec<&str> = root_a["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert!(names.contains(&"shared"));
        assert!(names.contains(&"stickers"));

        // Writes in session A are isolated from session B.
        workspace
            .write_scoped(&scope_a, "notes/secret.md", b"alice secret")
            .unwrap();
        assert!(workspace.read_scoped(&scope_b, "notes/secret.md", 0, false).is_err());
        let search_b = workspace.search_scoped(&scope_b, "", "secret").unwrap();
        assert!(search_b["matches"].as_array().unwrap().is_empty());
        let search_a = workspace.search_scoped(&scope_a, "", "secret").unwrap();
        assert_eq!(search_a["matches"][0]["path"], "notes/secret.md");

        // Direct access to physical sessions/ path is blocked.
        assert_eq!(
            workspace.list_scoped(&scope_a, "sessions", "").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            workspace
                .read_scoped(&scope_b, "sessions/anything", 0, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        // Moving from session A to shared/ publishes it for session B to read, and archiving shared/ stays in shared/archive/.
        let published = workspace
            .move_file_scoped(&scope_a, "notes/secret.md", "shared/faq.md", false)
            .unwrap();
        assert_eq!(published, "shared/faq.md");
        let read_b = workspace.read_scoped(&scope_b, "shared/faq.md", 0, false).unwrap();
        assert_eq!(read_b["data"], "alice secret");
        let archived = workspace.archive_file_scoped(&scope_a, "shared/faq.md").unwrap();
        assert_eq!(archived, "shared/archive/faq.md");

        // Materialized sticker is deduplicated in global stickers/<digest>.<ext>.
        let s1 = workspace.materialize_sticker(b"pngbytes", "deadbeef", "png").unwrap();
        let s2 = workspace.materialize_sticker(b"pngbytes", "deadbeef", "png").unwrap();
        assert_eq!(s1, "stickers/deadbeef.png");
        assert_eq!(s2, s1);

        // Per-session download pruning removes expired files under sessions/*/*/*/download/.
        let mut dl = workspace.begin_download_scoped(&scope_a, "pack.zip").unwrap();
        dl.take_file().unwrap().write_all(b"zip").unwrap();
        dl.publish_as("pack.zip").unwrap();
        let pruned = workspace
            .prune_downloads(std::time::Duration::from_secs(0))
            .unwrap();
        assert_eq!(pruned, 1);

        // Legacy sticker path fallback after migration to shared/
        workspace.write("shared/generated/legacy.png", b"legacy-png").unwrap();
        let legacy = workspace.snapshot_sticker::<1024>("generated/legacy.png").unwrap();
        assert_eq!(legacy.bytes.as_ref(), b"legacy-png");

        // Invalid digest is rejected by materialize_sticker
        assert!(workspace.materialize_sticker(b"x", "../evil", "png").is_err());
        assert!(workspace.materialize_sticker(b"x", "", "png").is_err());

        // Zone-aware archive_file (used by WebUI library.rs)
        workspace.write("shared/notes/doc.md", b"shared-doc").unwrap();
        let archived_shared = workspace.archive_file("shared/notes/doc.md").unwrap();
        assert_eq!(archived_shared, "shared/archive/notes/doc.md");
        assert!(workspace.archive_file("shared/archive/notes/doc.md").is_err());

        let sess_note = workspace.resolve_physical(&scope_a, "notes/s.md").unwrap();
        workspace.write(&sess_note, b"sess-doc").unwrap();
        let archived_sess = workspace.archive_file(&sess_note).unwrap();
        assert!(archived_sess.starts_with("sessions/"));
        assert!(archived_sess.ends_with("/archive/notes/s.md"));
        assert!(workspace.archive_file(&archived_sess).is_err());
    }
}
