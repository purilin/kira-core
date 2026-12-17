use crate::web_search::WebSearch;
use kira_ai::GoogleAuthentication;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, watch};

pub type GoogleAuth = Option<GoogleAuthentication>;

#[derive(Clone, Copy, Debug)]
pub struct KeyStatus {
    pub saved: bool,
    pub environment: bool,
    pub source: &'static str,
}

impl KeyStatus {
    fn new(saved: bool, environment: bool) -> Self {
        let source = if saved {
            "stored_key"
        } else if environment {
            "environment_key"
        } else {
            "missing"
        };
        Self {
            saved,
            environment,
            source,
        }
    }
}
const ACCOUNT_MARKER: &str = "agy-account\n";

pub struct ModelCredentials {
    pub speech: super::speech::Speech,
    database: PathBuf,
    // A key rotation swaps the client and its result cache as a unit.
    search: watch::Sender<Option<Arc<WebSearch>>>,
    pub openai_updates: watch::Sender<()>,
    path: PathBuf,
    auth: watch::Sender<GoogleAuth>,
    account_home: PathBuf,
    account_marker: PathBuf,
    image_key_path: PathBuf,
    write_lock: Mutex<()>,
}

impl ModelCredentials {
    pub fn load(database: &Path) -> Self {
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
            speech: super::speech::Speech::new(database),
            path,
            auth: watch::channel(value).0,
            account_home,
            account_marker,
            image_key_path,
            write_lock: Mutex::new(()),
        }
    }

    pub fn search_binding() -> String {
        crate::digest(&format!("web-search|{}", crate::web_search::ENDPOINT))
    }

    pub fn load_search(database: &Path) -> Option<Arc<WebSearch>> {
        let path = Self::service_path(database, &Self::search_binding());
        let saved = read_private(&path).ok().filter(|key| valid_key(key));
        WebSearch::new(saved).map(Arc::new)
    }

    pub fn search(&self) -> Option<Arc<WebSearch>> {
        self.search.borrow().clone()
    }

    pub fn google_auth_source(&self) -> &'static str {
        if let Some(auth) = self.auth() {
            match auth {
                GoogleAuthentication::ApiKey(_) => "stored_key",
                GoogleAuthentication::AccountHome(_) => "stored_account",
            }
        } else if std::env::var_os("GEMINI_API_KEY").is_some_and(|key| !key.is_empty()) {
            "environment_key"
        } else if std::env::var_os("KIRA_GOOGLE_ACP_HOME").is_some_and(|path| !path.is_empty()) {
            "account_directory"
        } else {
            "missing"
        }
    }

    pub fn search_status(&self) -> (KeyStatus, Option<(i64, &'static str)>) {
        let client = self.search();
        let last_check = client.as_ref().and_then(|c| c.last_check());
        let saved = client.is_some_and(|c| c.is_stored());
        let environment =
            std::env::var("BRAVE_SEARCH_API_KEY").is_ok_and(|k| valid_key(k.trim()));
        (KeyStatus::new(saved, environment), last_check)
    }

    pub fn openai_key_status(&self, binding: &str) -> io::Result<KeyStatus> {
        let saved = self.service_key(binding)?.is_some();
        let environment = std::env::var("OPENAI_API_KEY").is_ok_and(|k| valid_key(k.trim()));
        Ok(KeyStatus::new(saved, environment))
    }

    pub fn openai_binding(model: &chat_core::config::Model) -> String {
        crate::digest(&format!("openai|{}", kira_ai::openai_endpoint(model)))
    }

    fn service_path(database: &Path, binding: &str) -> PathBuf {
        let mut path = database.as_os_str().to_owned();
        path.push(format!(".service-{binding}.key"));
        PathBuf::from(path)
    }

    pub fn service_key(&self, binding: &str) -> io::Result<Option<String>> {
        match read_private(&Self::service_path(&self.database, binding)) {
            Ok(key) if valid_key(&key) => Ok(Some(key)),
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn save_service_key(&self, binding: &str, key: &str) -> io::Result<()> {
        let _guard = self.write_lock.lock().await;
        self.write_service_key(binding, key)
    }

    pub async fn save_search_key(&self, key: &str) -> io::Result<()> {
        let _guard = self.write_lock.lock().await;
        self.write_service_key(&Self::search_binding(), key)?;
        let saved = (!key.is_empty()).then(|| key.to_owned());
        self.search
            .send_replace(WebSearch::new(saved).map(Arc::new));
        Ok(())
    }

    pub async fn save_openai_key(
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

    pub fn subscribe(&self) -> watch::Receiver<GoogleAuth> {
        self.auth.subscribe()
    }

    pub fn auth(&self) -> GoogleAuth {
        self.auth.borrow().clone()
    }

    fn image_binding(config: &chat_core::config::ImageGeneration) -> String {
        crate::digest(&format!("image|{}", config.endpoint()))
    }

    pub fn image_credentials(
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

    pub async fn save_image_key(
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

    pub async fn save(&self, key: Arc<str>) -> io::Result<()> {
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

    pub fn account_home(&self) -> &Path {
        &self.account_home
    }

    pub async fn activate_account(&self) -> io::Result<()> {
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

pub fn valid_key(value: &str) -> bool {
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
