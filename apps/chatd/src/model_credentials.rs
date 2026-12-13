use crate::web_search::WebSearch;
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
    pub(crate) speech: crate::speech::Speech,
    database: PathBuf,
    // A key rotation swaps the client and its result cache as a unit.
    search: watch::Sender<Option<Arc<WebSearch>>>,
    pub(crate) openai_updates: watch::Sender<()>,
    path: PathBuf,
    auth: watch::Sender<GoogleAuth>,
    account_home: PathBuf,
    account_marker: PathBuf,
    image_key_path: PathBuf,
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
        let mut filename = database.as_os_str().to_os_string();
        filename.push(".image-key");
        let image_key_path = PathBuf::from(filename);
        Self {
            database: database.to_owned(),
            search: watch::channel(Self::load_search(database)).0,
            openai_updates: watch::channel(()).0,
            speech: crate::speech::Speech::new(database),
            path,
            auth: watch::channel(value).0,
            account_home,
            account_marker,
            image_key_path,
            write_lock: Mutex::new(()),
        }
    }

    pub(crate) fn search_binding() -> String {
        crate::digest(&format!("web-search|{}", crate::web_search::ENDPOINT))
    }

    pub(crate) fn load_search(database: &Path) -> Option<Arc<WebSearch>> {
        let path = Self::service_path(database, &Self::search_binding());
        let saved = read_private(&path).ok().filter(|key| valid_key(key));
        WebSearch::new(saved).map(Arc::new)
    }

    pub(crate) fn search(&self) -> Option<Arc<WebSearch>> {
        self.search.borrow().clone()
    }

    pub(crate) fn openai_binding(model: &chat_core::config::Model) -> String {
        crate::digest(&format!("openai|{}", rig_driver::openai_endpoint(model)))
    }

    fn service_path(database: &Path, binding: &str) -> PathBuf {
        let mut path = database.as_os_str().to_owned();
        path.push(format!(".service-{binding}.key"));
        PathBuf::from(path)
    }

    pub(crate) fn service_key(&self, binding: &str) -> io::Result<Option<String>> {
        match read_private(&Self::service_path(&self.database, binding)) {
            Ok(key) if valid_key(&key) => Ok(Some(key)),
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(crate) async fn save_service_key(&self, binding: &str, key: &str) -> io::Result<()> {
        let _guard = self.write_lock.lock().await;
        self.write_service_key(binding, key)
    }

    pub(crate) async fn save_search_key(&self, key: &str) -> io::Result<()> {
        let _guard = self.write_lock.lock().await;
        self.write_service_key(&Self::search_binding(), key)?;
        let saved = (!key.is_empty()).then(|| key.to_owned());
        self.search
            .send_replace(WebSearch::new(saved).map(Arc::new));
        Ok(())
    }

    pub(crate) async fn save_openai_key(
        &self,
        model: &chat_core::config::Model,
        key: &str,
    ) -> io::Result<()> {
        self.save_service_key(&Self::openai_binding(model), key)
            .await?;
        self.openai_updates.send_replace(());
        Ok(())
    }

    fn write_service_key(&self, binding: &str, key: &str) -> io::Result<()> {
        let path = Self::service_path(&self.database, binding);
        if key.is_empty() {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else if valid_key(key) {
            write_private(&path, key)
        } else {
            Err(io::ErrorKind::InvalidInput.into())
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<GoogleAuth> {
        self.auth.subscribe()
    }

    pub(crate) fn auth(&self) -> GoogleAuth {
        self.auth.borrow().clone()
    }

    fn image_binding(config: &chat_core::config::ImageGeneration) -> String {
        crate::digest(&format!("image|{}", config.endpoint()))
    }

    pub(crate) fn image_credentials(
        &self,
        config: &chat_core::config::ImageGeneration,
    ) -> (Option<Arc<str>>, &'static str) {
        match self.service_key(&Self::image_binding(config)) {
            Ok(Some(key)) => return (Some(key.into()), "stored_key"),
            Err(_) => return (None, "unreadable"),
            Ok(None) => {}
        }
        if let Ok(key) = std::env::var("KIRA_IMAGE_API_KEY")
            && valid_key(key.trim())
        {
            let endpoint = std::env::var("KIRA_IMAGE_BASE_URL")
                .unwrap_or_else(|_| chat_core::config::ImageGeneration::DEFAULT_API.to_owned());
            if endpoint.trim_end_matches('/') == config.endpoint() {
                return (Some(Arc::from(key.trim())), "environment_key");
            }
            return (None, "endpoint_mismatch");
        }
        if self.image_key_path.exists() {
            return (None, "unbound_key");
        }
        (None, "missing")
    }

    pub(crate) async fn save_image_key(
        &self,
        config: &chat_core::config::ImageGeneration,
        key: &str,
    ) -> io::Result<()> {
        let _lock = self.write_lock.lock().await;
        self.write_service_key(&Self::image_binding(config), key)?;
        // Old files have no trustworthy destination. Never auto-bind on a reload.
        if let Err(e) = std::fs::remove_file(&self.image_key_path)
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(event = "image.legacy_credential_cleanup_failed");
        }
        Ok(())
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

pub(super) fn write_private(path: &Path, value: &str) -> io::Result<()> {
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

pub(super) fn read_private(path: &Path) -> io::Result<String> {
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
