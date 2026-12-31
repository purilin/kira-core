pub use kira_protocol::authorization::{ActionAuthorization, EventAuthorization, Role};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

    /// Resolves the minimum role required for `tool` in `Mode::Roles`:
    /// 1. Exact tool name (`workspace.read`, `web_download`, ...)
    /// 2. Family wildcard (`<prefix>.*` where `<prefix>` precedes the first `.` or `_`)
    /// 3. Global wildcard (`*`)
    pub fn required_role(&self, tool: &str) -> Option<Role> {
        if let Some(&role) = self.min_role.get(tool) {
            return Some(role);
        }
        if let Some((prefix, _)) = tool.split_once(['.', '_'])
            && !prefix.is_empty()
        {
            for sep in ['.', '_'] {
                let wildcard = format!("{prefix}{sep}*");
                if let Some(&role) = self.min_role.get(&wildcard) {
                    return Some(role);
                }
            }
        }
        self.min_role.get("*").copied()
    }

    pub fn allows(&self, client: &str, role: Role, tool: &str) -> bool {
        self.mode == Mode::Legacy
            || self
                .required_role(tool)
                .is_some_and(|minimum| self.effective_role(client, role) >= minimum)
    }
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

    #[test]
    fn wildcard_rules_follow_exact_then_family_then_global_precedence() {
        let config: Permissions = toml::from_str(
            r#"
            [internal]
            mode = "roles"
            [internal.min_role]
            "*" = "admin"
            "workspace.*" = "user"
            "workspace.overwrite" = "admin"
            "web.*" = "guest"
            [internal.trusted_role_ceiling]
            platform_a = "admin"
            platform_b = "user"
        "#,
        )
        .unwrap();
        let rules = config.internal;

        // Exact match overrides family wildcard
        assert_eq!(
            rules.required_role("workspace.overwrite"),
            Some(Role::Admin)
        );
        assert!(!rules.allows("platform_a", Role::User, "workspace.overwrite"));
        assert!(rules.allows("platform_a", Role::Admin, "workspace.overwrite"));

        // Family wildcard matches both dot-separated and underscore-separated tool names
        assert_eq!(rules.required_role("workspace.move"), Some(Role::User));
        assert!(rules.allows("platform_a", Role::User, "workspace.move"));
        assert!(!rules.allows("platform_a", Role::Guest, "workspace.move"));

        assert_eq!(rules.required_role("web_download"), Some(Role::Guest));
        assert!(rules.allows("platform_a", Role::Guest, "web_download"));

        // Global wildcard catches tools without exact or family rule
        assert_eq!(rules.required_role("memory_manage"), Some(Role::Admin));
        assert!(!rules.allows("platform_a", Role::User, "memory_manage"));
        assert!(rules.allows("platform_a", Role::Admin, "memory_manage"));

        // Adapter ceiling still caps effective role even under wildcards
        assert!(!rules.allows("platform_b", Role::Admin, "memory_manage"));
        assert!(rules.allows("platform_b", Role::Admin, "workspace.move"));
    }

    #[test]
    fn underscore_wildcard_rules_match_family_tools() {
        let config: Permissions = toml::from_str(
            r#"
            [internal]
            mode = "roles"
            [internal.min_role]
            "web_*" = "user"
            [internal.trusted_role_ceiling]
            platform_a = "admin"
        "#,
        )
        .unwrap();
        let rules = config.internal;
        assert_eq!(rules.required_role("web_fetch"), Some(Role::User));
        assert_eq!(rules.required_role("web_download"), Some(Role::User));
        assert!(rules.allows("platform_a", Role::User, "web_download"));
        assert!(!rules.allows("platform_a", Role::Guest, "web_download"));
    }
}
