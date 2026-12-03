# Kira Core 开发入口

平台把自己的消息和操作映射为事件、工具和回执。宿主 `chatd` 负责连接与本地插件，`chat-core` 决定何时读、给模型看什么、如何记录动作，`rig-driver` 负责和模型供应商通信。

下一阶段的外部字段、协商和降级规则见[平台协议冻结草案](design/platform-contract-v1.md)。内部模块、记忆整理、管理接口和发布顺序见[实施总计划](superpowers/plans/2026-12-03-core-architecture-roadmap.md)。

按需查阅平台文档、通过 JSON 调用已授权操作的接口见[平台 API 发现与调用](design/adapter-api-discovery.md)。

## 一条消息如何经过系统

1. 适配器经 `/v1/connect` 提交事件。网关检查当前连接和账号，应用插件的注意力提示。SQLite 提交事件后才返回 `receipt`。相同客户端、账号、外部事件 ID 的重投沿用第一次的回执。[接入协议](adapter-protocol.md) · [事件类型](../crates/chat-core/src/event.rs) · [入箱](../crates/chat-core/src/inbox.rs)
2. 工作者在本地选取到期的未读批次，考虑唤醒、关注、焦点和静默窗口。回合可以直接等待。每次真正调用模型前，Core 先在 SQLite 中占用当天额度。[批次查询](../crates/chat-core/src/inbox/batches.rs) · [注意力决策](../crates/chat-core/src/attention.rs) · [回合调度](../crates/chat-core/src/turn.rs)
3. Core 提供触发事件、按顺序排列的未读事件、会话历史和本步可见工具。启用图片输入时，Core 在额度预留后通过适配器按需取图。Rig 将正文和图片与工具定义、先前的工具调用和结果编码为供应商请求。[模型接口](../crates/chat-core/src/model.rs) · [多模态接入](multimodal-protocol.md) · [Rig 编码](../crates/rig-driver/src/request.rs)
4. 模型可保持沉默、设置关注或请求多个工具。标明为同一人的普通私聊里，模型直接写出的完整最终正文会作为一条回复入队，首轮和工具续轮都适用。空白、截断、明确等待，以及已请求发送后重复给出的正文不会产生额外消息。Core 按返回顺序记录每次调用，每个待派发动作获得独立的 `action_id`。模型步骤、待发动作和后续步骤的恢复信息在同一事务提交。[回合写入与恢复](../crates/chat-core/src/inbox/turns.rs)
5. 工具运行时在宿主内执行本地插件，或将动作交给对应的在线平台。平台操作在发送前再次检查会话和权限，平台按 `action_id` 回执。重启时已派发但未确认的动作标记为 `unknown`，以免重复发送。[工具运行时](../apps/chatd/src/tool_runtime.rs) · [在线平台](../apps/chatd/src/platforms.rs) · [动作记录](../crates/chat-core/src/inbox/outbox.rs)

工具执行期间，同一会话接着发来的聊天消息会保留在收件箱。Core 拿到工具结果后，按接收顺序把这些补充交给模型，提示它合在一条回复里处理。若新消息到达时模型正在生成，Core 在写入动作前检查收件箱，在本轮预算内用新上下文重新判断。已完成的工具沿用原回执。需要核对线上某次连发时，可用 `chatd inspect action ID` 查看每条发送的 `turn_id`，再用 `chatd inspect turn ID` 对照该轮读到的 `event_seqs` 和各步调用。

## 改功能从哪里入手

| 需求 | 修改入口 | 验证重点 |
| --- | --- | --- |
| 接入新平台或新增平台操作 | 在外部适配器映射事件，握手时声明工具的参数、返回值和读写类型，给需要的来源会话授权。[平台接入协议](adapter-protocol.md) | 已授权会话能发现并执行该工具，回执只归属发出动作的连接。 |
| 新增本地能力 | 实现 `Plugin` 的工具或钩子，在宿主注册并按配置启用。[插件接口](../crates/chat-core/src/plugin.rs) · [本地插件示例](../apps/chatd/src/plugins.rs) | 可在没有在线客户端的进程内发现并执行，参数和返回值符合声明。 |
| 新增一种消息内容 | 先定义平台中立的事件表示，再确定未读和历史中分别给模型看什么，最后在驱动里编码供应商支持的输入形式。[事件](../crates/chat-core/src/event.rs) · [内容段与选图](../crates/chat-core/src/media.rs) · [历史读取](../crates/chat-core/src/inbox/history.rs) | 核对供应商实际收到的内容段和顺序，单个附件失败时其余内容照常处理。 |
| 调整阅读节奏 | 修改批次选择或注意力决策，外部适配器继续使用 `hint` 和 `delivery` 表达紧急程度与交互方式。[注意力测试](../crates/chat-core/tests/attention.rs) | 后台预算为零时仍能响应唤醒，连续消息合并，撤回能抑制待发回复。 |

`Inbox` 是共用的 SQLite 入口。客户端与授权、未读选择、历史、回合提交和动作派发分在各自的实现文件中。改持久化语义时一起检查重投、断线或重启后的行为。[存储实现](../crates/chat-core/src/inbox/) · [迁移与恢复测试](../crates/chat-core/tests/inbox.rs)

## 私聊中的主动联系

先在 `[budget]` 里留出主动调用额度（例如每天 1 次），再在 `config.toml` 写入目标私聊。每个人选一个首选会话。复制 WS `hello_ack.client_id` 和该私聊入站事件的 `account`、`conversation`。适配器须标注 `conversation_kind = "direct"` 并声明 `message.send`。路由和时区都支持热更新。

```toml
[social_contact]
timezone = "Asia/Shanghai"
quiet_start_hour = 22
quiet_end_hour = 9

[[social_contact.routes]]
person = "me"
client_id = "替换为 hello_ack 中的 ID"
account = "替换为适配器账号"
conversation = "替换为私聊 ID"
```

双方已有一次成功交流，且最近一天没有互动后，Core 才会在空闲时按后台检查周期考虑主动联系。离线、静默时段、没有额度或尚未收到上次问候的回应时均跳过。每个人每七天最多获得一次主动判断机会，模型选择沉默也算一次。对话里可以请她暂停、恢复或降低频率，移除配置中的路由可直接关闭。新配置的默认路由为空、主动额度为零。

普通对话里，模型可以顺手保留一个有期限的想法。你先开口时，她可以在当前私聊接着聊；你没开口时，她可以用它发起对话，也可以简单问好。Core 在事务里同时预留额度、认领机会，生成时或等待发送时收到同一会话的新消息会阻止旧问候发出。正在投递但未确认的动作沿用原有恢复规则，重启后不重发。该机制用于偶尔闲聊，精确定时提醒另见主动联系开发计划。

### 关系模式、时钟与 Web 搜索

新配置只需把 `proactive_cloud_calls_per_day` 设为正数即可允许关系模式主动联系。
Kira 根据已发生的私聊互动评估熟悉的对象。Core 检查实际私聊地址、平台发送能力、
之前的双向交流、安静时间和现有停联、冷却偏好。旧名单默认沿用原范围。可在
`[social_contact]` 内设 `relationship_mode = true` 开启模型建立关系的能力。
根级 `timezone` 同时设置对话当前时钟和主动联系静默时段，可填 `"Asia/Shanghai"`。
跨平台身份暂按独立私聊处理。

为 chatd 进程设置 `BRAVE_SEARCH_API_KEY` 后重启，会启用只读的 Web 搜索。模型可通过
工具发现查找 `web_search`，每轮至多发出一次搜索请求，每 UTC 日最多 20 次。相同查询
短时间内可复用结果。出站搜索服务与模型服务各自计费。

`chatd config init` 生成精简配置，`chatd config example` 展示其余可选项。
`chatd config show` 和进程的 `config.effective` 日志显示配置路径、修订号和功能状态。

## 本地管理

管理 HTTP 默认关闭。开启后使用独立的 loopback 监听与管理令牌，可查收件到动作回执、运行配置、预算和记忆任务。CLI 的 `inspect` 命令复用同一组诊断查询。 [管理接口与 OpenAPI](admin-api.md)

## 记忆、到期跟进与后台整理

普通私聊会在提示中附上当前对方的少量有效记忆。模型可以记住熟人的事实、纠正已有事实，
也可以保存对方明确要求的跟进。跟进使用本地观察到的私聊地址，并受预算、截止时间、
安静时段、停联和最新消息约束。已报结果或取消的交流可关闭该事项。

空闲时处理积压的来源和过期记录。语义摘要由 `[memory].semantic_calls_per_day` 控制，
默认 0。启用后每次只处理一个私聊的有限证据，同时计入当日模型总额度。待发动作和
交互回合优先。已遗忘、解绑、被撤回或过期的事实不会继续用于生成或派发。

目前仍以 8 项、16 KiB 作为最近历史默认值。`[turn].history_items` 和
`history_bytes` 可调整。合成回放中，提前 13 项出现的指代在 16/24 项配置下均可见，
8 项下可以通过历史搜索找回。实际模型的回答质量与开销取决于聊天语料和模型。

管理入口通过独立的本地监听提供运行状态、配置、记忆与任务接口。CLI 的
`chatd inspect event ID`、`chatd inspect turn ID` 和 `chatd inspect action ID`
可离线查看相同的诊断数据。[管理接口](admin-api.md)

### 空闲记忆整理

`[memory].semantic_calls_per_day` 大于零时，空闲 worker 用同一批已处理的聊天证据提取情景、熟人资格、画像事实和关系。整理器会收到这名私聊用户截至本批的发言天数、成功回复回合数、双向互动天数，以及本批至多两组问答节选。整理等本会话待发回复取得最终状态后使用原有的一次模型调用。画像和关系事实的引用来自用户发言。

实时和空闲整理提出的普通熟人判断，都要求同一私聊对象在至少两个 UTC 日期有平台确认成功的回复。每回合按入站触发消息的日期计算一次，发送到其他会话、群聊和无法归属到一个人的回合均排除。有明确邀请的私聊保留独立入口。历史记录按相同规则核对，撤回会使相应证据失效。

SQLite 保存来源与版本。人物资料和具体经历按会话召回，显式绑定的熟人事实仍按原受众规则读取。不同聊天可以共同积累有限的全局兴趣主题。无关对话不加载这些主题。人格由 `[persona]` 控制。

普通回复从写入出站队列起按可见文字长度计时，附加等待最多 2.5 秒。即时消息可先于其他回合仍在等待人工延迟的回复发送。
