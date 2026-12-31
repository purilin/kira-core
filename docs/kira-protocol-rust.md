# 使用 `kira-protocol` 开发 Rust 平台适配器

本文面向基于 Rust 编写的外部平台适配器，说明如何直接依赖独立的 `kira-protocol` crate 接入 `chatd` 的 WebSocket 网关，用编译期类型检查替代手写 `serde_json::json!({...})` 和人工对照源码 diff。

语言无关的线上传输语义与边界规则详见 [平台接入协议](adapter-protocol.md) 和 [多模态接入](multimodal-protocol.md)。

## 1. 引入依赖

`kira-protocol` 位于 `crates/kira-protocol`，**只依赖 `serde`、`serde_json`、`uuid`**，不引入 Tokio、Axum 或 SQLite，适合任意异步运行时或轻量客户端。

在适配器项目的 `Cargo.toml` 中添加：

```toml
[dependencies]
kira-protocol = { git = "https://github.com/purilin/kira-core.git", branch = "main" }
serde_json = "1"
uuid = { version = "1", features = ["v4", "serde"] }
```

## 2. 连接与握手（`Hello` / `HelloAck`）

连接 `ws://<host>/v1/connect`（或 `wss://`），HTTP 升级请求头携带：

```text
Authorization: Bearer <client_token>
```

> 令牌可在管理台「平台接入 → 接入新平台」生成，或通过 `chatd clients issue <label>` 签发。

连接建立后，用 `Hello::v1(...)` 组装能力声明并包装为 `ClientFrame::Hello` 发送：

```rust
use kira_protocol::{
    AUTHORIZATION_VERSION, ADAPTER_CONFIG_VERSION, ActorScope, AdapterConfigDeclaration,
    AdapterConfigScope, Authorization, ClientFrame, ConversationGuidance, EffectKind, Hello,
    MediaCapabilities, MessageSendCapabilities, Role, ServerFrame, TOOL_FILE_UPLOAD,
    TOOL_MEDIA_FETCH, TOOL_MESSAGE_SEND, ToolSpec,
};
use serde_json::json;
use std::collections::HashMap;

fn build_hello() -> ClientFrame {
    let mut hello = Hello::v1(["bot-account-1".to_string()]);
    hello.actor_scope = ActorScope::Account;

    // 1. 声明支持的标准内置工具
    hello.tools.insert(TOOL_MESSAGE_SEND.into());
    hello.tools.insert(TOOL_FILE_UPLOAD.into());

    // 2. 声明 message.send 扩展能力
    hello.message_send = MessageSendCapabilities {
        parts: true,
        reply: true,
        stickers: true,
        voice: false,
    };

    // 3. 声明按需媒体取回能力
    hello.media = MediaCapabilities {
        fetch: true,
        attachments: true,
    };

    // 4. 订阅处理态与回合结果通知
    hello.processing = true;
    hello.turn_status = true;

    // 5. 可选：注入平台场景说明（common / direct / group，每项上限 512 字节）
    hello.conversation_guidance = ConversationGuidance {
        common: Some("回复保持简短自然，不使用 Markdown 表格。".into()),
        direct: None,
        group: Some("群聊里只回复明确点名或直接相关的问题。".into()),
    };
    assert!(hello.conversation_guidance.oversized_field().is_none());

    // 6. 可选：启用适配器角色授权（一旦启用，该客户端会被永久固定为角色模式）
    hello.authorization = Some(Authorization {
        version: AUTHORIZATION_VERSION,
        revision: "rev-1".into(),
        standard: HashMap::from([
            (TOOL_MESSAGE_SEND.into(), Role::Guest),
            (TOOL_MEDIA_FETCH.into(), Role::User),
            (TOOL_FILE_UPLOAD.into(), Role::User),
        ]),
        routes: vec![],
        conversation_results: vec!["room.info".into()],
    });

    // 7. 可选：声明平台自定义工具（启用 authorization 时必须填写 min_role）
    let custom_tool = ToolSpec {
        id: "room.info".into(),
        category: "room".into(),
        description: "查询当前群聊的基本信息".into(),
        input_schema: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        output_schema: json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"],
            "additionalProperties": false
        }),
        effect: EffectKind::Read,
        activity_kind: None,
        min_role: Some(Role::Guest),
        usage: "需要确认群名或成员数时调用。".into(),
    };
    assert!(custom_tool.is_valid(), "ToolSpec 不符合 v1 schema 限制");
    hello.capabilities.push(custom_tool);

    // 8. 可选：启用管理台「适配器配置」侧通道
    hello = hello.with_adapter_config(AdapterConfigDeclaration {
        version: ADAPTER_CONFIG_VERSION,
        scopes: vec![AdapterConfigScope::Instance, AdapterConfigScope::Account],
        accounts: None,
    });

    ClientFrame::Hello(hello)
}
```

发送 `serde_json::to_string(&build_hello())?` 后，等待第一条文本帧并反序列化为 `ServerFrame`：

```rust
match serde_json::from_str::<ServerFrame>(&text)? {
    ServerFrame::HelloAck(ack) => {
        // ack.client_id, ack.actor_scope, ack.media, ack.message_send, ack.adapter_config, ack.commands ...
    }
    ServerFrame::Error(err) => {
        // 例如 code = "invalid_hello" / "invalid_capabilities" / "invalid_conversation_guidance"
        // 若是 guidance 超长，err.field 会给出具体超长字段名
    }
    other => { /* 非预期帧 */ }
}
```

## 3. 上报事件（`ClientFrame::Event`）

收到平台消息或交互后，构造 `Event` 并发送 `ClientFrame::Event(event)`：

```rust
use kira_protocol::{
    ClientFrame, ConversationKind, ConversationOptions, Delivery, Event, EventAuthorization, Hint,
    Role,
};
use serde_json::json;

let event = Event {
    account: "bot-account-1".into(),
    conversation: "group-1001".into(),
    external_event_id: "msg-9527".into(),
    kind: "message".into(), // 或 "interaction" / "message.retract" / "message.edit" / "interaction.cancel"
    actor: "user-42".into(),
    hint: Hint::Interactive, // 群聊普通消息用 Hint::Background，显式点名用 Hint::Wake
    content: json!({
        "text": "你好 Kira",
        "parts": [{ "type": "text", "text": "你好 Kira" }]
    }),
    conversation_options: ConversationOptions {
        conversation_kind: Some(ConversationKind::Group),
        delivery: Some(Delivery::Conversational),
        actor_name: Some("小明".into()),
        conversation_title: Some("开发群".into()),
        // 启用角色授权时，必须附带发言人角色和当前 revision
        authz: Some(EventAuthorization {
            role: Role::User,
            revision: "rev-1".into(),
        }),
        ..Default::default()
    },
};

let payload = serde_json::to_string(&ClientFrame::Event(event))?;
```

`chatd` 持久化成功后会返回 `ServerFrame::Receipt { seq, external_event_id }`；同一 `(account, external_event_id)` 重投会幂等返回原 `seq`。

## 4. 处理下行帧（`ServerFrame` 全量分派）

主循环收到文本帧时统一反序列化为 `ServerFrame` 并做 exhaustive `match`。以后 `kira-protocol` 新增或修改任何下行帧，编译器会直接报错提醒补齐：

```rust
use kira_protocol::{
    ClientFrame, FileUploadArgs, MediaErrorCode, MessageSendArgs, MessageSendResult, ServerFrame,
    TOOL_FILE_UPLOAD, TOOL_MESSAGE_SEND, encode_media_chunk,
};

async fn handle_server_frame(frame: ServerFrame) {
    match frame {
        ServerFrame::HelloAck(_ack) => {}
        ServerFrame::Receipt { seq, external_event_id } => {
            // 记录入箱回执
            let _ = (seq, external_event_id);
        }
        ServerFrame::Error(err) => {
            // 处理协议或事件错误：err.code / err.field / err.external_event_id
            let _ = err;
        }
        ServerFrame::Action(action) => {
            // 若启用角色授权，先校验 action.authorization（origin / actors / revision）
            let reply = match action.tool.as_str() {
                TOOL_MESSAGE_SEND => {
                    let args: MessageSendArgs = serde_json::from_value(action.arguments).unwrap();
                    // args.text / args.parts / args.reply_to / args.voice / args.sticker
                    // 若 args.voice 或 args.sticker 含 download_path（如 /v1/files/<uuid>），
                    // 用同一个 Authorization: Bearer <client_token> 拉取文件字节后再发送。
                    let data = serde_json::to_value(MessageSendResult {
                        message_id: Some("platform-msg-id".into()),
                        media_delivered: Some(true),
                    }).unwrap();
                    ClientFrame::Result {
                        action_id: action.action_id,
                        ok: true,
                        data: Some(data),
                        error: None,
                    }
                }
                TOOL_FILE_UPLOAD => {
                    let args: FileUploadArgs = serde_json::from_value(action.arguments).unwrap();
                    // 从 args.download_path 下载 args.size_bytes 字节并以 args.filename 发送
                    let _ = args;
                    ClientFrame::Result {
                        action_id: action.action_id,
                        ok: true,
                        data: None,
                        error: None,
                    }
                }
                custom_tool => {
                    // 分发到平台自定义工具，返回值需满足 ToolSpec.output_schema
                    let _ = custom_tool;
                    ClientFrame::Result {
                        action_id: action.action_id,
                        ok: true,
                        data: Some(serde_json::json!({"title": "开发群"})),
                        error: None,
                    }
                }
            };
            // 发送 serde_json::to_string(&reply)
            let _ = reply;
        }
        ServerFrame::AuthzCheck { request_id, check } => {
            // 校验 check.origin / check.actors / check.target / check.operation
            let resp = ClientFrame::AuthResult {
                request_id,
                decision: kira_protocol::Decision {
                    role: kira_protocol::Role::User,
                    allowed: true,
                    revision: "rev-1".into(),
                },
            };
            let _ = (check, resp);
        }
        ServerFrame::MediaRequest(req) => {
            // 1. 若本地已过期或找不到，回复 ClientFrame::media_error(req.request_id, MediaErrorCode::Expired)
            // 2. 否则按顺序发送：
            //    a) Text: ClientFrame::media_begin(req.request_id, req.mime.as_deref(), bytes.len() as u64)
            //    b) Binary: 按 MAX_CHUNK_BYTES (256 KiB) 切片，调用 encode_media_chunk(req.request_id, index, chunk)
            //    c) Text: ClientFrame::MediaEnd { request_id: req.request_id }
            let _ = (req, MediaErrorCode::Expired, encode_media_chunk);
        }
        ServerFrame::Processing(status) => {
            // 可用于展示「正在输入」状态，active=true 时默认 ttl_ms=45000
            let _ = status;
        }
        ServerFrame::TurnStatus(status) => {
            // 回合结束通知：status.turn_id / status.outcome / status.reply_count / status.event_seqs
            let _ = status;
        }
        ServerFrame::ConfigGet { request_id, account } => {
            // 构造 ConfigGetResult::ok(ConfigSnapshot { revision, groups })
            // 并序列化为 Value 通过 ClientFrame::ConfigResult { request_id, result } 返回
            let _ = (request_id, account);
        }
        ServerFrame::ConfigPatch { request_id, account, revision, changes } => {
            // 校验 revision 与 changes，成功返回 ConfigPatchResult::ok(new_rev)，
            // 失败返回 ConfigErrorResult::new("stale_config" | "invalid_value", msg)
            let _ = (request_id, account, revision, changes);
        }
        ServerFrame::CommandResult(res) => {
            // 按 res.request_id 匹配对应的 command.invoke；res.ok=true 时可直接发 res.summary 或按 res.data 渲染
            let _ = res;
        }
    }
}
```

权限变更时（如群成员角色变化），主动发送 `ClientFrame::AuthChanged { account, revision }` 通知 `chatd` 刷新缓存。

## 5. 上游升级与日常核对

以后 `kira-core` 更新协议时，适配器侧不再需要人工翻 `kira-gateway` / `chat-core` 的 diff：

```bash
cargo update -p kira-protocol
cargo check --all-targets
```

- 新增或改名的字段、工具常量、帧变体会直接触发编译错误。
- 在适配器单元测试里对每个自定义 `ToolSpec` 跑 `assert!(spec.is_valid())`，对 `ConversationGuidance` 跑 `assert!(guidance.oversized_field().is_none())`，可在上线前拦截所有握手校验失败。

## 6. 实现注意事项

- **保活与超时**：`chatd` 每 15 秒发送 WebSocket `Ping`，连续 60 秒无任何入站帧或单次写入超过 5 秒会断开连接。
- **文件下载认证**：`message.send` 的 `voice`/`sticker` 和 `file.upload` 里的 `download_path`（`/v1/files/{id}`）是短时会话票据（动作结束、过期或连接被替换前可重试下载），下载时必须携带同一适配器的 `Authorization: Bearer <token>`，且必须在动作超时前拉取完毕。
- **`action_id` 幂等**：网络闪断时同一个动作不会自动重发，但适配器侧仍建议按 `action_id` 去重。
- **二进制媒体分片**：务必使用 `kira_protocol::encode_media_chunk(request_id, chunk_index, slice)`，分片序号从 `0` 连续递增，单片不超过 `MAX_CHUNK_BYTES`（256 KiB）。

## 7. 调用宿主内置命令（`command.invoke` / `command.result`）

握手成功后可从 `ack.commands` 读取 Core 提供的内置命令列表（例如 `COMMAND_SYSINFO` 对应默认触发词 `/sysinfo`）。在平台层拦截到触发词后直接发送 `ClientFrame::CommandInvoke`，并在主读循环中匹配 `ServerFrame::CommandResult`：

```rust
use kira_protocol::{COMMAND_SYSINFO, ClientFrame, ServerFrame};
use serde_json::json;
use uuid::Uuid;

let req_id = Uuid::new_v4();
let frame = ClientFrame::CommandInvoke {
    request_id: req_id,
    command: COMMAND_SYSINFO.into(),
    account: Some("bot".into()),
    conversation: Some("room".into()),
    actor: Some("u1".into()),
    args: json!({}),
};
// 发送后继续驱动连接读循环，避免阻塞网关下发的 authz.check：
// ServerFrame::CommandResult(res) if res.ok => {
//     if let Some(text) = res.summary { /* 直接回发给平台 */ }
// }
```
