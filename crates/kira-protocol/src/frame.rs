//! Bidirectional WebSocket frames exchanged between platform adapters and `chatd`.

use crate::{
    adapter_config::AdapterConfigDeclaration,
    authorization::{ActionAuthorization, Authorization, AuthorizationAck, Check, Decision},
    command::{CommandResultFrame, CommandSpec},
    event::{ConversationKind, Event},
    media::{MediaAck, MediaCapabilities, MediaErrorCode, MediaRequestFrame},
    message::MessageSendCapabilities,
    scope::ActorScope,
    tool::ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use uuid::Uuid;

/// Maximum UTF-8 byte length for each `conversation_guidance` field.
pub const MAX_CONVERSATION_GUIDANCE_BYTES: usize = 512;

/// Optional platform-provided scenario guidance injected into conversation context.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ConversationGuidance {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub common: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl ConversationGuidance {
    pub fn is_empty(&self) -> bool {
        self.common.is_none() && self.direct.is_none() && self.group.is_none()
    }

    pub fn oversized_field(&self) -> Option<&'static str> {
        [
            ("conversation_guidance.common", &self.common),
            ("conversation_guidance.direct", &self.direct),
            ("conversation_guidance.group", &self.group),
        ]
        .into_iter()
        .find_map(|(field, value)| {
            value
                .as_ref()
                .is_some_and(|text| text.len() > MAX_CONVERSATION_GUIDANCE_BYTES)
                .then_some(field)
        })
    }

    pub fn for_kind(&self, kind: Option<ConversationKind>) -> Vec<&str> {
        let specific = match kind {
            Some(ConversationKind::Direct) => self.direct.as_deref(),
            Some(ConversationKind::Group) => self.group.as_deref(),
            None => None,
        };
        [self.common.as_deref(), specific]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .collect()
    }
}

/// Initial handshake sent by a platform adapter after WebSocket upgrade.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Hello {
    pub version: u32,
    pub accounts: HashSet<String>,
    #[serde(default)]
    pub actor_scope: ActorScope,
    #[serde(default)]
    pub tools: HashSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<ToolSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<Authorization>,
    #[serde(default)]
    pub media: MediaCapabilities,
    #[serde(default)]
    pub message_send: MessageSendCapabilities,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub processing: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_status: bool,
    #[serde(default, skip_serializing_if = "ConversationGuidance::is_empty")]
    pub conversation_guidance: ConversationGuidance,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub adapter_config: Value,
}

impl Hello {
    /// Create a minimal v1 `hello` frame for the given accounts.
    pub fn v1(accounts: impl IntoIterator<Item = String>) -> Self {
        Self {
            version: crate::PROTOCOL_VERSION,
            accounts: accounts.into_iter().collect(),
            actor_scope: ActorScope::default(),
            tools: HashSet::new(),
            capabilities: Vec::new(),
            authorization: None,
            media: MediaCapabilities::default(),
            message_send: MessageSendCapabilities::default(),
            processing: false,
            turn_status: false,
            conversation_guidance: ConversationGuidance::default(),
            adapter_config: Value::Null,
        }
    }

    /// Attach a typed `adapter_config` declaration to this `hello` frame.
    pub fn with_adapter_config(mut self, declaration: AdapterConfigDeclaration) -> Self {
        self.adapter_config =
            serde_json::to_value(declaration).expect("AdapterConfigDeclaration is serializable");
        self
    }
}

/// Handshake acknowledgement sent by `chatd` after accepting `hello`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct HelloAck {
    pub version: u32,
    pub client_id: String,
    #[serde(default)]
    pub actor_scope: ActorScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_config: Option<AdapterConfigDeclaration>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub turn_status: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub processing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_send: Option<MessageSendCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaAck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<AuthorizationAck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandSpec>,
}

/// Error frame sent by `chatd` when a handshake or event frame is rejected.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ErrorFrame {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_event_id: Option<String>,
}

impl ErrorFrame {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            field: None,
            external_event_id: None,
        }
    }

    pub fn with_field(code: impl Into<String>, field: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            field: Some(field.into()),
            external_event_id: None,
        }
    }

    pub fn for_event(code: impl Into<String>, external_event_id: Option<String>) -> Self {
        Self {
            code: code.into(),
            field: None,
            external_event_id,
        }
    }
}

/// Outbound action dispatch sent by `chatd` to an adapter.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ActionFrame {
    pub tool: String,
    pub action_id: i64,
    pub account: String,
    pub conversation: String,
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<ActionAuthorization>,
}

/// Ephemeral processing / typing indicator sent by `chatd`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProcessingFrame {
    pub account: String,
    pub conversation: String,
    pub external_event_id: String,
    pub active: bool,
    pub ttl_ms: u64,
}

/// Structured terminal error metadata attached to `turn.status` when a turn fails unrecoverably.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TurnError {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Terminal turn status notification sent by `chatd` when `turn_status` is negotiated.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct TurnStatusFrame {
    pub turn_id: i64,
    pub account: String,
    pub conversation: String,
    pub event_seqs: Vec<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    pub reply_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TurnError>,
}

/// Text WebSocket frame sent from a platform adapter to `chatd`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello(Hello),
    #[serde(rename = "config.result")]
    ConfigResult {
        request_id: Uuid,
        #[serde(flatten)]
        result: Value,
    },
    Event(Event),
    #[serde(rename = "authz.result")]
    AuthResult {
        request_id: Uuid,
        #[serde(flatten)]
        decision: Decision,
    },
    #[serde(rename = "authz.changed")]
    AuthChanged {
        account: String,
        revision: String,
    },
    Result {
        action_id: i64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Value>,
    },
    #[serde(rename = "media.begin")]
    MediaBegin {
        request_id: Uuid,
        #[serde(default)]
        mime: Value,
        #[serde(default)]
        size_bytes: Value,
    },
    #[serde(rename = "media.end")]
    MediaEnd {
        request_id: Uuid,
    },
    #[serde(rename = "media.error")]
    MediaError {
        request_id: Uuid,
        #[serde(default)]
        code: Value,
    },
    #[serde(rename = "command.invoke")]
    CommandInvoke {
        request_id: Uuid,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        actor: Option<String>,
        #[serde(default)]
        args: Value,
    },
}

impl ClientFrame {
    /// Construct a typed `media.begin` frame.
    pub fn media_begin(request_id: Uuid, mime: Option<&str>, size_bytes: u64) -> Self {
        Self::MediaBegin {
            request_id,
            mime: mime.map_or(Value::Null, |m| Value::String(m.to_owned())),
            size_bytes: Value::from(size_bytes),
        }
    }

    /// Construct a typed `media.error` frame.
    pub fn media_error(request_id: Uuid, code: MediaErrorCode) -> Self {
        Self::MediaError {
            request_id,
            code: Value::String(code.as_str().to_owned()),
        }
    }
}

/// Text WebSocket frame sent from `chatd` to a platform adapter.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    HelloAck(HelloAck),
    Error(ErrorFrame),
    Receipt {
        seq: i64,
        external_event_id: String,
    },
    Action(ActionFrame),
    #[serde(rename = "authz.check")]
    AuthzCheck {
        request_id: Uuid,
        check: Check,
    },
    #[serde(rename = "media.request")]
    MediaRequest(MediaRequestFrame),
    Processing(ProcessingFrame),
    #[serde(rename = "turn.status")]
    TurnStatus(TurnStatusFrame),
    #[serde(rename = "config.get")]
    ConfigGet {
        request_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    #[serde(rename = "config.patch")]
    ConfigPatch {
        request_id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        revision: String,
        changes: Value,
    },
    #[serde(rename = "command.result")]
    CommandResult(CommandResultFrame),
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use crate::{
        adapter_config::AdapterConfigScope,
        authorization::Role,
        media::{MAX_ATTACHMENT_BYTES, MAX_CHUNK_BYTES, MAX_IMAGE_BYTES, decode_media_chunk, encode_media_chunk},
        scope::Scope,
    };
    use serde_json::json;

    #[test]
    fn client_hello_and_server_ack_round_trip() {
        let mut hello = Hello::v1(["bot".into()]);
        hello.actor_scope = ActorScope::Account;
        hello.tools.insert(crate::TOOL_MESSAGE_SEND.into());
        hello.processing = true;
        hello.turn_status = true;
        hello.media = MediaCapabilities {
            fetch: true,
            attachments: true,
        };
        hello.message_send = MessageSendCapabilities {
            stickers: true,
            voice: false,
            parts: true,
            reply: true,
        };
        hello.conversation_guidance.common = Some("Be concise.".into());
        hello = hello.with_adapter_config(AdapterConfigDeclaration {
            version: crate::ADAPTER_CONFIG_VERSION,
            scopes: vec![AdapterConfigScope::Instance],
            accounts: None,
        });

        let wire = serde_json::to_value(ClientFrame::Hello(hello)).unwrap();
        assert_eq!(wire["type"], "hello");
        assert_eq!(wire["version"], 1);
        assert_eq!(wire["actor_scope"], "account");
        assert_eq!(wire["message_send"]["stickers"], true);
        assert!(wire["message_send"].get("voice").is_none());
        assert_eq!(wire["adapter_config"]["scopes"], json!(["instance"]));

        let decoded: ClientFrame = serde_json::from_value(wire).unwrap();
        assert!(matches!(decoded, ClientFrame::Hello(h) if h.version == 1 && h.processing));

        let ack = ServerFrame::HelloAck(HelloAck {
            version: crate::PROTOCOL_VERSION,
            client_id: "qq".into(),
            actor_scope: ActorScope::Account,
            adapter_config: Some(AdapterConfigDeclaration {
                version: crate::ADAPTER_CONFIG_VERSION,
                scopes: vec![AdapterConfigScope::Instance],
                accounts: None,
            }),
            turn_status: true,
            processing: true,
            message_send: Some(MessageSendCapabilities {
                stickers: true,
                voice: false,
                parts: true,
                reply: true,
            }),
            media: Some(MediaAck {
                version: crate::MEDIA_VERSION,
                max_chunk_bytes: MAX_CHUNK_BYTES,
                max_image_bytes: Some(MAX_IMAGE_BYTES),
                attachments: true,
                max_attachment_bytes: Some(MAX_ATTACHMENT_BYTES),
            }),
            authorization: Some(AuthorizationAck {
                version: crate::AUTHORIZATION_VERSION,
            }),
            commands: vec![CommandSpec {
                name: crate::COMMAND_SYSINFO.into(),
                default_trigger: Some("/sysinfo".into()),
                description: "Host system info".into(),
                min_role: Some(Role::Admin),
                args_schema: None,
            }],
        });
        let ack_json = serde_json::to_value(&ack).unwrap();
        assert_eq!(ack_json["type"], "hello_ack");
        assert_eq!(ack_json["client_id"], "qq");
        assert_eq!(ack_json["media"]["max_chunk_bytes"], MAX_CHUNK_BYTES);
        assert_eq!(serde_json::from_value::<ServerFrame>(ack_json).unwrap(), ack);
    }

    #[test]
    fn dotted_frame_types_match_wire_contract() {
        let req_id = Uuid::nil();
        let authz_check = ServerFrame::AuthzCheck {
            request_id: req_id,
            check: Check {
                origin: Scope {
                    client_id: "qq".into(),
                    account: "bot".into(),
                    conversation: "room".into(),
                },
                actors: vec!["u1".into()],
                target: Scope {
                    client_id: "qq".into(),
                    account: "bot".into(),
                    conversation: "room".into(),
                },
                operation: "message.send".into(),
                arguments: None,
                action_id: Some(7),
            },
        };
        let v = serde_json::to_value(&authz_check).unwrap();
        assert_eq!(v["type"], "authz.check");
        assert_eq!(serde_json::from_value::<ServerFrame>(v).unwrap(), authz_check);

        let authz_res = ClientFrame::AuthResult {
            request_id: req_id,
            decision: Decision {
                role: Role::User,
                allowed: true,
                revision: "r1".into(),
            },
        };
        let v = serde_json::to_value(&authz_res).unwrap();
        assert_eq!(v["type"], "authz.result");
        assert_eq!(v["allowed"], true);
        assert_eq!(v["role"], "user");

        let turn_status = ServerFrame::TurnStatus(TurnStatusFrame {
            turn_id: 42,
            account: "bot".into(),
            conversation: "room".into(),
            event_seqs: vec![41, 42],
            read_reason: Some("wake".into()),
            delivery: Some("conversational".into()),
            outcome: Some("replied".into()),
            reply_count: 1,
            error: None,
        });
        let v = serde_json::to_value(&turn_status).unwrap();
        assert_eq!(v["type"], "turn.status");
        assert_eq!(serde_json::from_value::<ServerFrame>(v).unwrap(), turn_status);

        let media_begin = ClientFrame::media_begin(req_id, Some("image/png"), 1234);
        let v = serde_json::to_value(&media_begin).unwrap();
        assert_eq!(v["type"], "media.begin");
        assert_eq!(v["mime"], "image/png");
        assert_eq!(v["size_bytes"], 1234);

        let media_err = ClientFrame::media_error(req_id, MediaErrorCode::Expired);
        let v = serde_json::to_value(&media_err).unwrap();
        assert_eq!(v["type"], "media.error");
        assert_eq!(v["code"], "expired");

        let cfg_patch = ServerFrame::ConfigPatch {
            request_id: req_id,
            account: Some("bot".into()),
            revision: "rev1".into(),
            changes: json!({"enabled": true}),
        };
        let v = serde_json::to_value(&cfg_patch).unwrap();
        assert_eq!(v["type"], "config.patch");
        assert_eq!(serde_json::from_value::<ServerFrame>(v).unwrap(), cfg_patch);
    }

    #[test]
    fn binary_media_chunk_round_trip() {
        let id = Uuid::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
        let frame = encode_media_chunk(id, 3, b"hello");
        assert_eq!(decode_media_chunk(&frame), Some((id, Some((3, b"hello".as_slice())))));
        assert_eq!(decode_media_chunk(&frame[..16]), Some((id, None)));
        assert_eq!(decode_media_chunk(&frame[..15]), None);
    }

    #[test]
    fn command_invoke_and_result_round_trip() {
        let req_id = Uuid::nil();
        let invoke = ClientFrame::CommandInvoke {
            request_id: req_id,
            command: crate::COMMAND_SYSINFO.into(),
            account: Some("bot".into()),
            conversation: Some("room".into()),
            actor: Some("u1".into()),
            args: json!({}),
        };
        let wire = serde_json::to_value(&invoke).unwrap();
        assert_eq!(wire["type"], "command.invoke");
        assert_eq!(wire["command"], "sysinfo");
        let decoded: ClientFrame = serde_json::from_value(wire).unwrap();
        assert!(matches!(decoded, ClientFrame::CommandInvoke { command, .. } if command == "sysinfo"));

        let res = ServerFrame::CommandResult(CommandResultFrame::ok(
            req_id,
            crate::COMMAND_SYSINFO,
            Some("[sysinfo] ok".into()),
            json!({"uptime": {"process_secs": 10}}),
        ));
        let wire = serde_json::to_value(&res).unwrap();
        assert_eq!(wire["type"], "command.result");
        assert_eq!(wire["ok"], true);
        assert_eq!(wire["summary"], "[sysinfo] ok");
        assert_eq!(serde_json::from_value::<ServerFrame>(wire).unwrap(), res);
    }

    #[test]
    fn hello_ack_defaults_actor_scope_when_omitted() {
        let raw = r#"{"type":"hello_ack","version":1,"client_id":"client-a","message_send":{"parts":true,"reply":true}}"#;
        let frame: ServerFrame = serde_json::from_str(raw).unwrap();
        match frame {
            ServerFrame::HelloAck(ack) => {
                assert_eq!(ack.client_id, "client-a");
                assert_eq!(ack.actor_scope, ActorScope::default());
            }
            other => panic!("expected HelloAck, got {other:?}"),
        }
    }
}
