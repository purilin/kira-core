# Kira 按需查询和调用平台 API

**状态**　已实现。适配器通过 WebSocket v1 的 `hello.capabilities` 发布能力，继续用 `action` 和 `result` 执行并回报。[接入协议](../adapter-protocol.md)

## 模型平时看到什么

平台侧只给模型三个入口。模型通过 Rig 的结构化工具调用传参。历史、记忆和工作目录继续由 Core 管理，接入一个平台无需重新实现这些能力。

| 模型入口 | 用途 | 谁决定目标 |
| --- | --- | --- |
| `message_send(text 或 parts, reply_to?)` | 向当前聊天发一条消息。分开发三条就调用三次。 | Core 复制入站的客户端、账号和会话，模型只写内容。 |
| `platform_docs(platform?, category?, query?, operation?, cursor?)` | 浏览分类、按关键词找操作、查看某一项怎么用。可直接从关键词开始。 | Core 从当前会话有权使用的能力中检索。 |
| `platform_call(operation, arguments)` | 选中文档里的操作，提交 JSON 参数，获得该次实际执行的结果。 | Core 从操作引用还原适配器、账号、目标会话与能力，再交给适配器执行。 |

平常你说“我到家了”，Kira 可以直接输出“到家就好”。确认是同一人的普通私聊时，完整的最终正文会作为一条 `message.send` 进入当前聊天的发送队列。首步、看图后和查询历史后都适用。选择沉默就结束并留空，等下一条可以用 `attention_watch`。工具调用所在步骤的附言、截断的正文、已请求发送或等待后续写的正文均不额外投递。群聊、未标明类型的会话和主动联系继续用显式发送。

## 文档怎样查，额度花在哪里

适配器通过现有 `hello.capabilities` 提交每个操作的 `id`、`category`、说明、用法、输入和输出 schema、读写属性。Core 在本地从已授权的目录生成文档。适配器凭据保留在适配器进程里。

1. 空查询返回可见的平台和分类及数量。按分类或关键词查时，每项返回能力名、用途、目标的账号和会话标识和一个不透明的 `operation` 引用。
2. 命中唯一一项时，同一页直接返回参数、返回值、适配器在 `usage` 提供的用法或示例和该引用。多个候选由模型选一项取详情。每页最多 8 项，页面上限 8 KiB，明细上限 16 KiB。游标绑定查询条件、来源会话和目录版本。
3. 查文档本身只查本地，不访问平台、不调用另一个模型。模型**读完结果再决定**仍然占一次推理。按关键词直接命中时，一次读操作通常用三步推理完成（查文档、调用、根据结果回答），每步计入现有回合与每日预算。模型已持有有效引用时可直接调用。普通私聊回复只需一次推理。先浏览分类再查看多个候选时，每次查询也占一个步骤。若要在同一回合完成这么长的流程，可以按需调高 `[turn].max_model_calls`，默认是 4。
4. 文档失效后返回 `stale_operation` 让模型重新查。预算不足以继续时记录回合停止原因。已执行的写操作沿用原回执，恢复后不会因为重新查询文档就执行第二遍。

## 一个实际例子

你在群里问“刚才那个投票谁赢了”。假设适配器已声明并获准在本群查询投票，模型定向查询 `platform_docs({"category":"poll","query":"投票结果"})`。下面是唯一命中的明细示例。引用值仅作演示。

```json
{
  "operation": "op_7d3",
  "id": "poll.get",
  "target_label": "current conversation",
  "effect": "read",
  "input_schema": {"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},
  "output_schema": {"type":"object","properties":{"winner":{"type":"string"}},"required":["winner"]},
  "usage": "id 为当前群的投票编号，例如 p1"
}
```

从聊天记录取得实际投票编号 `p42` 后，模型调用 `platform_call({"operation":"op_7d3","arguments":{"id":"p42"}})`。Core 落库并沿用现有 WebSocket 帧。

```jsonl
{"type":"action","action_id":74,"account":"bot","conversation":"room","tool":"poll.get","arguments":{"id":"p42"}}
{"type":"result","action_id":74,"ok":true,"data":{"winner":"周五"}}
```

Core 用 `action_id` 关联结果并在续步交给模型。模型读到 `{"status":"succeeded","data":{"winner":"周五"}}`，随后用 `message_send` 在群里回答。若投票已经删除，适配器返回失败原因，Kira 可以解释查不到什么。

换成“给我的小号说晚安”，当前聊天的 `message_send` 始终指向你正在说话的窗口。Kira 可以通过文档找到已授权的目标会话发送能力，再按该接口发。若“小号”无法对应已确认的账号，就询问你指哪一个。联系人解析可以由适配器提供查询能力，也可使用宿主已确认的关联。关系亲疏影响她愿不愿意去说。可投递地址和跨会话授权分别由账号关联和宿主提供。

## JSON 怎么交给适配器

外层固定为 `operation` 和 `arguments`。v1 的 `arguments` 顶层为对象，可以按能力约定承载嵌套对象、数组、数字、布尔值和空值。平台原生 API 要求顶层数组等格式时，适配器可约定一个 `payload` 字段并在本地解包。模型无需构造 WebSocket 帧或填写路由、凭证、`action_id`。投票、戳一戳等业务字段均由适配器定义。一次调用对应一个文档操作和一份回执。

- 引用由 Core 根据已鉴权的来源、目标、操作及其版本签发或查表。重启后的回合能从持久化调用与结果恢复。调用时重新核对在线能力、当前授权和 schema。排队期间撤销授权也要在派发点生效。
- 目标绑定在引用上。适配器必须把动作信封中的账号和会话作为执行边界。允许 JSON 自带任意收件人、任意原生方法的转发器无法落实这项授权。需要跨聊天发送的能力应按具体目标授权，参数只描述要发什么。
- 参数和结果复用 v1 的 16 KiB 上限，文档和工具结果作为带来源的数据呈现。只读操作返回实际查询结果。写操作先入 outbox，将成功回执、明确拒绝或未收到确认分别记录为 `succeeded`、`rejected`、`unknown`。断线或超时后的未知写入不自动重发。适配器按 `action_id` 去重。
- 对当前聊天的普通文本、提及和引用优先使用标准发送路径，才能出现在助手历史并沿用发送节奏、撤回检查。通过 `platform_call` 执行的原生操作，包括平台自己的跨会话发消息能力，记录为工具调用和回执。标准发送路径负责对话历史中的助手消息。

## 和当前实现衔接

Core 从当前会话的授权目录生成分类和明细。站内历史、Web 搜索、工作目录与 Rust 插件继续通过 `tools_find` 使用。正常聊天至少保留一个发送工具槽位。有已授权的在线平台能力且当步剩余至少三个工具槽位时，Core 同时提供 `platform_docs` 和 `platform_call`。代码入口在 [平台工具](../../crates/chat-core/src/platform_api.rs)、[回合](../../crates/chat-core/src/turn.rs)和[动作执行](../../crates/kira-capabilities/src/tools/mod.rs)。

回归测试覆盖分类分页、唯一命中、操作级 JSON 校验、跨会话引用和目录变更。网关集成测试让模型查出跨适配器的投票 API，再调用它并接收结果。续轮测试覆盖已确认查询后的恢复。

## 参考项目与取舍

- Cloudflare 的 API MCP 将大量接口收在 `search()` 和 `execute()` 后面，模型按需查 OpenAPI。Kira 借鉴这两个入口的拆分。本项目已有带 schema 的动作队列，一次发一个 JSON 操作就能完成需要的调用，也省去运行模型生成脚本的开销。[Cloudflare Code Mode](https://blog.cloudflare.com/code-mode-mcp/)
- MCP 的 `tools/list` 支持游标分页，`tools/call` 按名称和参数调用，并可返回结构化结果。这里复用发现、调用和返回结果的习惯，适配器继续使用现有 WebSocket 帧与持久化动作编号。[MCP 工具协议](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)
- Anthropic 的 Tool Search 会在需要时加载命中的工具，也允许高频工具一直可见。Kira 原来的平台工具接近这种方式，优点是模型直接得到某个操作的原生参数 schema。固定 JSON 入口减少动态工具的数量，代价是参数错误更多地依靠 Core 校验。返回明细时附短用例，返回 `invalid_arguments` 时可按该用例和 schema 修正。[Anthropic 工具发现与调用示例](https://www.anthropic.com/research/advanced-tool-use)

`tools_find` 完整返回时使用原有候选数组。候选超过当前回合容量时，返回带 `matches`、`truncated: true`、`total_matches` 和 `hint` 的对象。空查询被截断时还会提供 `categories`，按类别列出当前范围内的命中数。模型可以按工具名称或类别继续搜索。可见工具槽位只有两个且查询命中多项时，模型先收到截断提示，再缩小查询以加载单个工具。

### 工具查询后的收尾

模型调用和工具调用都沿用配置的硬上限。最后一次模型调用或仅剩一个工具位置时，Core 只提供已获授权的 message_send 和可见空间允许时的 turn_silent。明确沉默不产生平台动作。若任一上限为 1，该轮只作答或保持沉默。并行查询预留一个回复位置，独立的多条发送仍按原限额有序处理。每日额度、调用失败和输出截断仍可能让回合提前结束。

私聊纯文本回退仅由最后一条消息末尾的独立取消指令阻止，具体意图、引用和改口交给模型结合合批内容判断。已发送、选择等待、截断、跨用户混合和群聊仍不使用私聊纯文本回退。
