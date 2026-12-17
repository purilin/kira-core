//! Admin-facing model discovery and Google ACP login helpers.

use crate::{GoogleAuthentication, google_acp};

pub async fn google_acp_models() -> Result<Vec<rig_core::serde_json::Value>, &'static str> {
    google_acp_models_with_key(None).await
}

pub async fn google_acp_models_with_key(
    key: Option<std::sync::Arc<str>>,
) -> Result<Vec<rig_core::serde_json::Value>, &'static str> {
    google_acp_models_with_auth(key.map(GoogleAuthentication::ApiKey)).await
}

pub async fn google_acp_models_with_auth(
    auth: Option<GoogleAuthentication>,
) -> Result<Vec<rig_core::serde_json::Value>, &'static str> {
    google_acp::discover_models(auth).await
}

pub fn google_acp_login_command(
    home: &std::path::Path,
    workspace: &std::path::Path,
) -> Result<tokio::process::Command, String> {
    let agent = google_acp::GoogleAcp::new(
        "auto",
        None,
        Some(GoogleAuthentication::AccountHome(home.to_owned())),
    )?;
    let mut command = agent.command(workspace);
    command.args(["acp", "--login"]);
    Ok(command)
}
