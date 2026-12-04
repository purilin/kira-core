use rig_driver::GoogleAuthentication;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, watch};

pub(crate) type GoogleAuth = Option<GoogleAuthentication>;
const ACCOUNT_MARKER: &str = "agy-account\n";

pub(crate) struct ModelCredentials {
    path: PathBuf,
    auth: watch::Sender<GoogleAuth>,
    account_home: PathBuf,
    account_marker: PathBuf,
    write_lock: Mutex<()>,
}

impl ModelCredentials {
    pub(crate) fn load(database: &Path) -> Self {
        let mut filename = database.as_os_str().to_os_string();
        filename.push(".gemini-key");
        let path = PathBuf::from(filename);
        let mut home_name = database.as_os_str().to_os_string();
        home_name.push(".agy");
        let account_home = PathBuf::from(home_name);
        let mut mode_name = database.as_os_str().to_os_string();
        mode_name.push(".agy-active");
        let account_marker = PathBuf::from(mode_name);
        let active_account =
            read_private(&account_marker).is_ok_and(|value| value == ACCOUNT_MARKER);
        let value = if active_account {
            Some(GoogleAuthentication::AccountHome(account_home.clone()))
        } else {
            match read_private(&path) {
                Ok(key) if valid_key(&key) => Some(GoogleAuthentication::ApiKey(Arc::from(key))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                _ => {
                    tracing::warn!(
                        event = "model.credentials_unreadable",
                        provider = "google_acp"
                    );
                    None
                }
            }
        };
        Self {
            path,
            auth: watch::channel(value).0,
            account_home,
            account_marker,
            write_lock: Mutex::new(()),
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<GoogleAuth> {
        self.auth.subscribe()
    }

    pub(crate) fn auth(&self) -> GoogleAuth {
        self.auth.borrow().clone()
    }

    pub(crate) async fn save(&self, key: Arc<str>) -> io::Result<()> {
        let _lock = self.write_lock.lock().await;
        write_private(&self.path, &key)?;
        match std::fs::remove_file(&self.account_marker) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.auth
            .send_replace(Some(GoogleAuthentication::ApiKey(key)));
        Ok(())
    }

    pub(crate) fn account_home(&self) -> &Path {
        &self.account_home
    }

    pub(crate) async fn activate_account(&self) -> io::Result<()> {
        let _lock = self.write_lock.lock().await;
        write_private(&self.account_marker, ACCOUNT_MARKER)?;
        self.auth
            .send_replace(Some(GoogleAuthentication::AccountHome(
                self.account_home.clone(),
            )));
        Ok(())
    }
}

fn write_private(path: &Path, value: &str) -> io::Result<()> {
    // The same-directory rename publishes the replacement atomically.
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(value.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn read_private(path: &Path) -> io::Result<String> {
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
    Ok(key)
}
