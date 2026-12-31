//! Unified host-tool policy table and extensible `Tool` / `ToolRegistry` contract.
//!
//! Single source of truth for host tool constraints (`direct_only`, `admin_only`,
//! workspace dependencies, and config switches) so catalog filtering and dispatch
//! authorization never drift apart.

use chat_core::{
    catalog::ToolSpec,
    config::Config,
    permissions::Role,
    turn::{Action, ActionStatus},
};
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = ActionStatus> + Send + 'a>>;

/// Declarative single-layer policy rule for a built-in host tool.
#[derive(Debug, Clone, Copy)]
pub struct HostToolRule {
    pub id: &'static str,
    pub direct_only: bool,
    pub admin_only: bool,
    pub requires_workspace: bool,
    pub required_perms: &'static [&'static str],
}

const HOST_TOOL_RULES: &[HostToolRule] = &[
    HostToolRule {
        id: "intent_manage",
        direct_only: true,
        admin_only: false,
        requires_workspace: false,
        required_perms: &[],
    },
    HostToolRule {
        id: "intent_read",
        direct_only: true,
        admin_only: false,
        requires_workspace: false,
        required_perms: &[],
    },
    HostToolRule {
        id: "audio_transcribe",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "mcp_list",
        direct_only: true,
        admin_only: true,
        requires_workspace: false,
        required_perms: &[],
    },
    HostToolRule {
        id: "mcp_call",
        direct_only: true,
        admin_only: true,
        requires_workspace: false,
        required_perms: &[],
    },
    HostToolRule {
        id: "runtime_status",
        direct_only: false,
        admin_only: true,
        requires_workspace: false,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.overwrite",
        direct_only: true,
        admin_only: true,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.shared_write",
        direct_only: true,
        admin_only: true,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.document",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.image",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.search",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.save_sticker",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.move",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.edit",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "workspace.archive",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
    HostToolRule {
        id: "web_download",
        direct_only: false,
        admin_only: false,
        requires_workspace: true,
        required_perms: &[],
    },
];

pub fn host_tool_rule(tool: &str) -> Option<&'static HostToolRule> {
    HOST_TOOL_RULES.iter().find(|rule| rule.id == tool)
}

/// Returns `true` when `tool` is restricted to private (direct) conversations.
pub fn is_direct_only(tool: &str) -> bool {
    host_tool_rule(tool).is_some_and(|rule| rule.direct_only)
}

/// Evaluates the single-layer host tool policy (role ceiling, direct-only scope,
/// workspace dependency, dependent permissions, and feature switches).
pub fn evaluate_host_policy(
    config: &Config,
    client: &str,
    role: Role,
    tool: &str,
    direct: bool,
) -> bool {
    let policy = &config.permissions.internal;
    let role = policy.effective_role(client, role);
    let allows = |name| policy.allows(client, role, name);
    let options = &config.tools;

    if !allows(tool) {
        return false;
    }
    let legacy = policy.mode == chat_core::permissions::Mode::Legacy;
    if tool.starts_with("workspace.")
        && (!config.workspace.enabled || (legacy && role < options.workspace_min_role))
    {
        return false;
    }

    if let Some(rule) = host_tool_rule(tool) {
        if rule.direct_only && !direct {
            return false;
        }
        if rule.admin_only && role != Role::Admin {
            return false;
        }
        if rule.requires_workspace && !config.workspace.enabled {
            return false;
        }
        if !rule.required_perms.iter().all(|perm| allows(perm)) {
            return false;
        }
    }

    match tool {
        "intent_manage" | "intent_read" => {
            options.background_tasks && (!legacy || role >= options.background_min_role)
        }
        "audio_transcribe" => options.transcription_enabled,
        "mcp_list" | "mcp_call" => !options.mcp_url.is_empty() && !options.mcp_tools.is_empty(),
        "web_search" => options.web_search_enabled,
        crate::web_fetch::TOOL => {
            options.web_fetch_enabled && (!legacy || role >= options.web_fetch_min_role)
        }
        crate::web_download::TOOL => {
            options.web_fetch_enabled
                && (!legacy || (role >= options.web_fetch_min_role && role >= options.workspace_min_role))
        }
        "workspace.overwrite" => options.workspace_overwrite,
        _ => true,
    }
}

/// Single extensible contract for registering dynamic host-side tools.
pub trait Tool: Send + Sync {
    fn id(&self) -> &'static str;
    fn model_name(&self) -> String {
        self.id().replace('.', "_")
    }
    fn spec(&self) -> ToolSpec;
    fn min_role(&self) -> Role {
        Role::User
    }
    fn direct_only(&self) -> bool {
        false
    }
    fn execute<'a>(&'a self, action: &'a Action) -> ToolFuture<'a>;
}

/// Central registry for dynamic tool lookup, single-layer permission filtering,
/// and dispatch.
#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<&'static str, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) {
        self.tools.insert(tool.id(), Arc::new(tool));
    }

    pub fn get(&self, id: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(id)
    }

    /// Single-layer authorization check: verifies direct-only scope and minimum role.
    pub fn is_allowed(&self, id: &str, role: Role, direct: bool) -> bool {
        let Some(tool) = self.tools.get(id) else {
            return false;
        };
        if tool.direct_only() && !direct {
            return false;
        }
        role >= tool.min_role()
    }

    pub fn visible_specs(&self, role: Role, direct: bool) -> Vec<ToolSpec> {
        self.tools
            .values()
            .filter(|t| (!t.direct_only() || direct) && role >= t.min_role())
            .map(|t| t.spec())
            .collect()
    }

    pub async fn dispatch(&self, action: &Action, role: Role, direct: bool) -> ActionStatus {
        let Some(id) = action.tool.as_deref() else {
            return ActionStatus::Rejected;
        };
        if !self.is_allowed(id, role, direct) {
            return ActionStatus::Rejected;
        }
        let Some(tool) = self.tools.get(id) else {
            return ActionStatus::Rejected;
        };
        tool.execute(action).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chat_core::catalog::EffectKind;
    use serde_json::json;

    struct DummyTool;
    impl Tool for DummyTool {
        fn id(&self) -> &'static str {
            "demo.echo"
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                id: self.id().into(),
                category: "demo".into(),
                description: "Echo test".into(),
                input_schema: json!({"type":"object"}),
                output_schema: json!({"type":"object"}),
                effect: EffectKind::Read,
                activity_kind: None,
                min_role: Some(self.min_role()),
                usage: String::new(),
            }
        }
        fn min_role(&self) -> Role {
            Role::Admin
        }
        fn direct_only(&self) -> bool {
            true
        }
        fn execute<'a>(&'a self, _action: &'a Action) -> ToolFuture<'a> {
            Box::pin(async { ActionStatus::SucceededWith(json!({"ok": true})) })
        }
    }

    #[test]
    fn registry_enforces_single_layer_role_and_direct_scope() {
        let mut reg = ToolRegistry::new();
        reg.register(DummyTool);
        assert!(reg.is_allowed("demo.echo", Role::Admin, true));
        assert!(!reg.is_allowed("demo.echo", Role::User, true));
        assert!(!reg.is_allowed("demo.echo", Role::Admin, false));
        assert_eq!(reg.visible_specs(Role::Admin, true).len(), 1);
        assert_eq!(reg.visible_specs(Role::User, true).len(), 0);
        assert!(is_direct_only("mcp_call"));
        assert!(is_direct_only("workspace.overwrite"));
        assert!(!is_direct_only("web_search"));
        assert!(!is_direct_only("workspace.save_sticker"));
    }

    #[test]
    fn workspace_save_sticker_allows_group_users_without_hidden_siblings() {
        let mut config = Config::default();
        config.workspace.enabled = true;
        config.tools.workspace_min_role = Role::User;
        assert!(evaluate_host_policy(
            &config,
            "kira-web",
            Role::User,
            "workspace.save_sticker",
            false,
        ));

        config.permissions.internal.mode = chat_core::permissions::Mode::Roles;
        config
            .permissions
            .internal
            .trusted_role_ceiling
            .insert("kira-web".into(), Role::User);
        config
            .permissions
            .internal
            .min_role
            .insert("workspace.save_sticker".into(), Role::User);
        config
            .permissions
            .internal
            .min_role
            .insert("workspace.read".into(), Role::User);
        assert!(evaluate_host_policy(
            &config,
            "kira-web",
            Role::User,
            "workspace.save_sticker",
            true,
        ));
        config
            .permissions
            .internal
            .min_role
            .insert("workspace.write".into(), Role::User);
        assert!(evaluate_host_policy(
            &config,
            "kira-web",
            Role::User,
            "workspace.save_sticker",
            false,
        ));
    }

    #[test]
    fn workspace_shared_write_stays_admin_direct_even_under_wildcard() {
        let mut config = Config::default();
        config.workspace.enabled = true;
        config.permissions.internal.mode = chat_core::permissions::Mode::Roles;
        config
            .permissions
            .internal
            .trusted_role_ceiling
            .insert("qq".into(), Role::Admin);
        config
            .permissions
            .internal
            .min_role
            .insert("workspace.*".into(), Role::User);
        // Regular user is blocked even with workspace.* = user
        assert!(!evaluate_host_policy(
            &config,
            "qq",
            Role::User,
            "workspace.shared_write",
            true,
        ));
        // Admin in group chat is also blocked (direct_only)
        assert!(!evaluate_host_policy(
            &config,
            "qq",
            Role::Admin,
            "workspace.shared_write",
            false,
        ));
        // Admin in direct chat is allowed
        assert!(evaluate_host_policy(
            &config,
            "qq",
            Role::Admin,
            "workspace.shared_write",
            true,
        ));
    }
}
