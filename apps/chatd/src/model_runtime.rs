//! One immutable model/config pair per generation. All lanes can run requests
//! concurrently without holding the settings lock or sharing chat history.
use crate::model_credentials::ModelCredentials;
use chat_core::config::Config;
use rig_driver::RigDriver;
use std::sync::Arc;
use tokio::sync::watch;

pub(crate) type Models = watch::Receiver<Arc<ModelRuntime>>;
pub(crate) struct ModelRuntime {
    pub config: Config,
    pub driver: Option<Arc<RigDriver>>,
}

impl ModelRuntime {
    fn load(config: Config, credentials: &ModelCredentials, previous: Option<&Self>) -> Arc<Self> {
        let driver = if config.model.name.trim().is_empty() {
            None
        } else if let Some(old) = previous
            && old.config.model == config.model
            && old.config.persona.system_prompt == config.persona.system_prompt
            && old.config.social_contact.timezone == config.social_contact.timezone
            && old.driver.is_some()
        {
            old.driver.clone()
        } else {
            let driver = if config.model.provider == "openai" {
                credentials
                    .service_key(&ModelCredentials::openai_binding(&config.model))
                    .map_err(|_| "Stored chat credential cannot be read".to_owned())
                    .and_then(|key| {
                        RigDriver::from_settings_with_credentials(&config.model, None, key)
                    })
            } else {
                RigDriver::from_settings_with_google_auth(&config.model, credentials.auth())
            };
            match driver {
                Ok(driver) => Some(Arc::new(
                    driver
                        .with_persona(&config.persona.system_prompt)
                        .with_timezone(&config.social_contact.timezone),
                )),
                Err(reason) => {
                    tracing::warn!(event="model.configuration_failed",%reason);
                    None
                }
            }
        };
        Arc::new(Self { config, driver })
    }
}

pub(crate) fn subscribe(
    mut settings: watch::Receiver<Config>,
    credentials: Arc<ModelCredentials>,
) -> (Models, impl Future<Output = ()>) {
    let mut google = credentials.subscribe();
    let mut openai = credentials.openai_updates.subscribe();
    let config = settings.borrow_and_update().clone();
    let (tx, rx) = watch::channel(ModelRuntime::load(config, &credentials, None));
    let reload = async move {
        loop {
            // Only rebuild the active provider. A new ACP login can reuse the
            // same directory, so its path alone is not a sufficient cache key.
            let provider = tokio::select! {
                changed=settings.changed()=>{if changed.is_err(){return;} None}
                changed=google.changed()=>{if changed.is_err(){return;} Some("google_acp")}
                changed=openai.changed()=>{if changed.is_err(){return;} Some("openai")}
            };
            if provider.is_some_and(|name| settings.borrow().model.provider != name) {
                continue;
            }
            let config = settings.borrow_and_update().clone();
            let previous = tx.borrow().clone();
            let next = ModelRuntime::load(
                config,
                &credentials,
                provider.is_none().then_some(&previous),
            );
            if tx.send(next).is_err() {
                return;
            }
        }
    };
    (rx, reload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn openai_keys_are_live_and_bound_to_the_configured_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let mut config = Config::default();
        config.model.name = "test-model".into();
        config.model.base_url = Some("https://a.example/v1".into());
        let credentials = Arc::new(ModelCredentials::load(&db));
        credentials
            .save_openai_key(&config.model, "first")
            .await
            .unwrap();
        let (_tx, rx) = watch::channel(config.clone());
        let (mut lane, reload) = subscribe(rx, credentials.clone());
        let worker = tokio::spawn(reload);
        let first = lane.borrow().driver.clone().unwrap();
        credentials
            .save_openai_key(&config.model, "second")
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), lane.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(!Arc::ptr_eq(&first, lane.borrow().driver.as_ref().unwrap()));
        let reloaded = ModelCredentials::load(&db);
        assert_eq!(
            reloaded
                .service_key(&ModelCredentials::openai_binding(&config.model))
                .unwrap()
                .as_deref(),
            Some("second")
        );
        config.model.base_url = Some("https://b.example/v1".into());
        assert!(
            reloaded
                .service_key(&ModelCredentials::openai_binding(&config.model))
                .unwrap()
                .is_none()
        );
        worker.abort();
    }

    #[tokio::test]
    async fn workers_share_a_driver_until_model_inputs_or_login_change() {
        let mut config = Config::default();
        config.model.provider = "google_acp".into();
        config.model.name = "test-model".into();
        let (settings, rx) = watch::channel(config);
        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(ModelCredentials::load(&dir.path().join("test.db")));
        credentials.save("fixture".into()).await.unwrap();
        let (mut lane, reload) = subscribe(rx, credentials.clone());
        let worker = tokio::spawn(reload);
        let maintenance = lane.clone();
        let snapshot = || maintenance.borrow().driver.clone().unwrap();
        let first = lane.borrow().driver.clone().unwrap();
        assert!(Arc::ptr_eq(&first, &snapshot()));
        settings.send_modify(|c| c.tools.background_tasks = true);
        lane.changed().await.unwrap();
        assert!(lane.borrow().config.tools.background_tasks);
        assert!(Arc::ptr_eq(&first, &snapshot()));
        settings.send_modify(|c| c.persona.system_prompt.push_str(" hello"));
        lane.changed().await.unwrap();
        let second = snapshot();
        assert!(!Arc::ptr_eq(&first, &second));
        credentials.save("fixture".into()).await.unwrap();
        lane.changed().await.unwrap();
        assert!(!Arc::ptr_eq(&second, &snapshot()));
        settings.send_modify(|c| c.model.name.clear());
        lane.changed().await.unwrap();
        assert!(maintenance.borrow().driver.is_none());
        drop(settings);
        worker.await.unwrap();
    }
}
