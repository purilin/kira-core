# Kira Core 开发入口

平台把自己的消息和操作映射为事件、工具和回执。宿主 `chatd` 负责连接与本地插件，`chat-core` 决定何时读、给模型看什么、如何记录动作，`rig-driver` 负责和模型供应商通信。

## 一条消息如何经过系统

1. 适配器经 `/v1/connect` 提交事件。网关检查当前连接和账号，应用插件的注意力提示。SQLite 提交事件后才返回 `receipt`。相同客户端、账号、外部事件 ID 的重投沿用第一次的回执。[接入协议](adapter-protocol.md) · [事件类型](../crates/chat-core/src/event.rs) · [入箱](../crates/chat-core/src/inbox.rs)
2. 工作者在本地选取到期的未读批次，考虑唤醒、关注、焦点和静默窗口。回合可以直接等待。每次真正调用模型前，Core 先在 SQLite 中占用当天额度。[批次查询](../crates/chat-core/src/inbox/batches.rs) · [注意力决策](../crates/chat-core/src/attention.rs) · [回合调度](../crates/chat-core/src/turn.rs)
3. Core 提供触发事件、按顺序排列的未读事件、会话历史和本步可见工具。启用图片输入时，Core 在额度预留后通过适配器按需取图。Rig 将正文和图片与工具定义、先前的工具调用和结果编码为供应商请求。[模型接口](../crates/chat-core/src/model.rs) · [多模态接入](multimodal-protocol.md) · [Rig 编码](../crates/rig-driver/src/request.rs)
4. 普通模型文本留在回合内。模型可保持沉默、设置关注或请求多个工具。Core 按返回顺序记录每次调用，每个待派发动作获得独立的 `action_id`。模型步骤、待发动作和后续步骤的恢复信息在同一事务提交。[回合写入与恢复](../crates/chat-core/src/inbox/turns.rs)
5. 工具运行时在宿主内执行本地插件，或将动作交给对应的在线平台。平台操作在发送前再次检查会话和权限，平台按 `action_id` 回执。重启时已派发但未确认的动作标记为 `unknown`，以免重复发送。[工具运行时](../apps/chatd/src/tool_runtime.rs) · [在线平台](../apps/chatd/src/platforms.rs) · [动作记录](../crates/chat-core/src/inbox/outbox.rs)

## 改功能从哪里入手

| 需求 | 修改入口 | 验证重点 |
| --- | --- | --- |
| 接入新平台或新增平台操作 | 在外部适配器映射事件，握手时声明工具的参数、返回值和读写类型，给需要的来源会话授权。[平台接入协议](adapter-protocol.md) | 已授权会话能发现并执行该工具，回执只归属发出动作的连接。 |
| 新增本地能力 | 实现 `Plugin` 的工具或钩子，在宿主注册并按配置启用。[插件接口](../crates/chat-core/src/plugin.rs) · [本地插件示例](../apps/chatd/src/plugins.rs) | 可在没有在线客户端的进程内发现并执行，参数和返回值符合声明。 |
| 新增一种消息内容 | 先定义平台中立的事件表示，再确定未读和历史中分别给模型看什么，最后在驱动里编码供应商支持的输入形式。[事件](../crates/chat-core/src/event.rs) · [内容段与选图](../crates/chat-core/src/media.rs) · [历史读取](../crates/chat-core/src/inbox/history.rs) | 核对供应商实际收到的内容段和顺序，单个附件失败时其余内容照常处理。 |
| 调整阅读节奏 | 修改批次选择或注意力决策，外部适配器继续使用 `hint` 和 `delivery` 表达紧急程度与交互方式。[注意力测试](../crates/chat-core/tests/attention.rs) | 后台预算为零时仍能响应唤醒，连续消息合并，撤回能抑制待发回复。 |

`Inbox` 是共用的 SQLite 入口。客户端与授权、未读选择、历史、回合提交和动作派发分在各自的实现文件中。改持久化语义时一起检查重投、断线或重启后的行为。[存储实现](../crates/chat-core/src/inbox/) · [迁移与恢复测试](../crates/chat-core/tests/inbox.rs)
