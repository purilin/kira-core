use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, watch};

pub(crate) type GoogleKey = Option<Arc<str>>;

pub(crate) struct ModelCredentials {
    path: PathBuf,
    key: watch::Sender<GoogleKey>,
    write_lock: Mutex<()>,
}

impl ModelCredentials {
    pub(crate) fn load(database: &Path) -> Self {
        let mut filename = database.as_os_str().to_os_string();
        filename.push(".gemini-key");
        let path = PathBuf::from(filename);
        let value = match read_key(&path) {
            Ok(key) => Some(Arc::from(key)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => {
                tracing::warn!(
                    event = "model.credentials_unreadable",
                    provider = "google_acp"
                );
                None
            }
        };
        Self {
            path,
            key: watch::channel(value).0,
            write_lock: Mutex::new(()),
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<GoogleKey> {
        self.key.subscribe()
    }

    pub(crate) fn key(&self) -> GoogleKey {
        self.key.borrow().clone()
    }

    pub(crate) async fn save(&self, key: Arc<str>) -> io::Result<()> {
        let _lock = self.write_lock.lock().await;
        // The same-directory rename publishes the replacement atomically.
        let directory = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(key.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|error| error.error)?;
        self.key.send_replace(Some(key));
        Ok(())
    }
}

pub(crate) fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn read_key(path: &Path) -> io::Result<String> {
    use rustix::fs::{Mode, OFlags, open};
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let info = file.metadata()?;
    if !info.is_file() || info.permissions().mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut key = String::new();
    file.take(1025).read_to_string(&mut key)?;
    if !valid_key(&key) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(key)
}
