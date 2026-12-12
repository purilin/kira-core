use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Guest,
    User,
    Admin,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EventAuthorization {
    pub role: Role,
    pub revision: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    pub internal: InternalPermissions,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InternalPermissions {
    pub mode: Mode,
    pub min_role: BTreeMap<String, Role>,
    pub trusted_role_ceiling: BTreeMap<String, Role>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Legacy,
    Roles,
}

impl InternalPermissions {
    pub fn effective_role(&self, client: &str, reported: Role) -> Role {
        match self.mode {
            Mode::Legacy => reported,
            Mode::Roles => reported.min(
                self.trusted_role_ceiling
                    .get(client)
                    .copied()
                    .unwrap_or_default(),
            ),
        }
    }

    pub fn allows(&self, client: &str, role: Role, tool: &str) -> bool {
        self.mode == Mode::Legacy
            || self
                .min_role
                .get(tool)
                .is_some_and(|minimum| self.effective_role(client, role) >= *minimum)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ActionAuthorization {
    pub origin: crate::catalog::Scope,
    pub actors: Vec<String>,
    pub revision: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_tool_role_is_capped_by_the_authenticated_adapter() {
        let config: Permissions = toml::from_str(
            r#"
            [internal]
            mode = "roles"
            [internal.min_role]
            history_search = "user"
            "workspace.read" = "admin"
            [internal.trusted_role_ceiling]
            platform_a = "admin"
        "#,
        )
        .unwrap();
        let rules = config.internal;
        assert!(rules.allows("platform_a", Role::Admin, "workspace.read"));
        assert!(rules.allows("platform_a", Role::User, "history_search"));
        assert!(!rules.allows("platform_a", Role::Guest, "history_search"));
        assert!(!rules.allows("platform_a", Role::Admin, "workspace.write"));
        assert!(!rules.allows("platform_b", Role::Admin, "workspace.read"));
    }
}
