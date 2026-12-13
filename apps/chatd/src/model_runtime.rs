//! One immutable model/config pair per generation. All lanes can run requests
//! concurrently without holding the settings lock or sharing chat history.
use crate::model_credentials::GoogleAuth;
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
    fn load(config: Config, auth: GoogleAuth, previous: Option<&Self>) -> Arc<Self> {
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
            match RigDriver::from_settings_with_google_auth(&config.model, auth) {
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
    mut auth: watch::Receiver<GoogleAuth>,
) -> (Models, impl Future<Output = ()>) {
    let config = settings.borrow_and_update().clone();
    let key = auth.borrow_and_update().clone();
    let (tx, rx) = watch::channel(ModelRuntime::load(config, key, None));
    let reload = async move {
        loop {
            let renewed = tokio::select! {
                changed = settings.changed() => {
                    if changed.is_err() { return; }
                    false
                }
                changed = auth.changed() => {
                    if changed.is_err() { return; }
                    true
                }
            };
            // A fresh sign-in may use the same account directory. Discard the
            // old idle ACP process even if the credential path did not change.
            if renewed && settings.borrow().model.provider != "google_acp" {
                // Do not interrupt an unrelated background job on Google login.
                continue;
            }
            let config = settings.borrow_and_update().clone();
            let (key, renewed) = {
                let key = auth.borrow_and_update();
                (key.clone(), renewed || key.has_changed())
            };
            let previous = tx.borrow().clone();
            let reset = renewed && config.model.provider == "google_acp";
            let next = ModelRuntime::load(config, key, (!reset).then_some(&previous));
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
    use rig_driver::GoogleAuthentication;
    #[tokio::test]
    async fn workers_share_a_driver_until_model_inputs_or_login_change() {
        let mut config = Config::default();
        config.model.provider = "google_acp".into();
        config.model.name = "test-model".into();
        let (settings, rx) = watch::channel(config);
        let auth = Some(GoogleAuthentication::ApiKey("fixture".into()));
        let (keys, auth_rx) = watch::channel(auth.clone());
        let (mut lane, reload) = subscribe(rx, auth_rx);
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
        keys.send_replace(auth);
        lane.changed().await.unwrap();
        assert!(!Arc::ptr_eq(&second, &snapshot()));
        settings.send_modify(|c| c.model.name.clear());
        lane.changed().await.unwrap();
        assert!(maintenance.borrow().driver.is_none());
        drop(settings);
        worker.await.unwrap();
    }
}
