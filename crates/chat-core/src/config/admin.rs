use serde::Deserialize;
use std::net::SocketAddr;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Admin {
    /// A separate loopback listener. Omit to disable HTTP administration.
    pub listen: Option<SocketAddr>,
}

impl Admin {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self
            .listen
            .is_some_and(|address| !address.ip().is_loopback())
        {
            return Err("admin.listen: expected a loopback address".into());
        }
        Ok(())
    }
}
