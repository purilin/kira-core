# Kira 会话处理与多工具调用实施计划

> 给接手的模型：从第一个未勾选任务开始，使用 superpowers:executing-plans 按顺序实施。每项先跑失败用例，再实现，再跑回归并更新进度。复现和验收都使用本地模型替身。

**目标**　一次模型响应能请求多个工具，Kira 能接住一段连续对话、决定何时开口，并通过已连接的 WS 客户端使用平台能力。用户能在默认 TOML 里直接调整人格和节奏。

**架构**　客户端负责平台事件转换与动作确认。Rust 核心负责入箱、批次、上下文、预算、工具执行和 SQLite 事务。Rig 驱动负责把一个请求交给供应商、完整保留一次响应中的调用，再按供应商格式组装后续步骤。

**基线**　提交 `5a4d4cb`，Rust 2024、Rig 0.47.1、Tokio、SQLx/SQLite、Axum WS。原有总体设计与长期记忆路线见[总计划](2026-12-02-rust-rig-chat-core.md)。本轮先补会话和工具能力，熟人画像、关系图谱沿用原计划后续里程碑。

## 实施记录

本轮实现位于 `codex/conversation-tools`。平台开发者可直接查看 [WS 协议和配置示例](../../adapter-protocol.md)。回归使用临时数据库、本地 OpenAI 兼容模拟供应商和真实 WS 帧。

- 同一模型响应的工具调用全部解析。三条发送外部动作分别确认；旧库动作 ID 保留；第二条结果未知时跳过同一步后续发送。
- 人格与配置模板可直接编辑。合批使用核心收件时间，测试可改写临时数据库时间推进；历史包含已读入站、已确认的 Kira 发言、当前授权下的查询结果。
- 结构化编辑、撤回和取消在派发前检查；自由文本使用同一发言人的少量显式取消短语，后续按常规调度进入上下文。首轮模型请求报错时记录失败；已开始的多步查询保存续轮和请求次数。
- WS 工具清单支持协议文档所列的 JSON Schema 子集。扩展钩子是同步的原生 Rust 接口，供短时本地逻辑使用。工具授权由宿主明确签发，实时检查目标作用域。
- 下列任务保留最初的逐项测试设计。当前覆盖范围可用工作区现有的集成测试核对，包括无权限 WS 连接、其他客户端伪造回执、双平台和本地插件、带类型的等待、收件合批、撤回、升级与重启后续轮。

## 起点与边界

已用仓库现有 `target/debug/chatd`、本地 OpenAI 兼容模拟端点、临时 SQLite 和 v1 WS 客户端复现。一次 completion 明确返回三个 `message_send`，ID 为 `call-1/2/3`，正文依次为 `part-1/2/3`。客户端只收到 `part-1`，确认后数据库只有一条 `succeeded`。用户那次线上调用缺少供应商返回的调用列表，实际请求个数未知。

| 单位 | 由谁分配 | 用来判断什么 |
|---|---|---|
| 会话 | Core 用 `(client_id, account, conversation)` 标识 | 哪些消息可以合批，发言会给谁看到 |
| 回合 `turn_id` | Core，首版复用触发事件的稳定 `seq` | 从一批消息被读到本轮结束 |
| 模型步骤 `step_no` | Core，回合内从 0 编号 | 一次实际供应商请求消耗一次云预算 |
| 工具调用 `call_id`、`ordinal` | 供应商给 ID，Core 记录该响应中的顺序（从 0 起） | 同名工具可以出现多次，结果逐项对应 |
| 外部动作 `action_id` | SQLite 分配全局唯一整数 | WS 请求、独立回执、崩溃恢复及审计 |

**共同约束。** v1 路由始终是 `/v1/connect`；平台主动连接；账号、凭据和 OneBot `echo` 留在适配端；核心日志默认只记元数据。纯文本模型输出保持静默。每天默认云请求上限 20、主动子上限 0。收件、合并、等待、发送已生成的三条消息都不另调模型。需要读取工具结果继续推理时才发起下一步并单独计费。

**重点回归。** 同名多调用或相同文本可能被误去重（1–2）；数据库升级或断线可能重复发送（2）；批量阅读可能漏掉新到事件或跨账号混入（4–5）；新消息可能让已生成回复过时（6）；客户端重连、重名工具与迟到结果可能把动作交给错误的目标（7–8）。

## 任务与验收

每个任务可独立提交。本地使用已有工具链，或在仓库根目录进入 `nix develop`。下面列出的测试名是要添加的用例；用过滤器运行时确认实际执行了测试，显示 `0 tests` 不能算通过。

### 1. Rig 保留一次响应中的所有调用

- [ ] 在 `crates/rig-driver/tests/provider.rs` 增加 `one_completion_keeps_ordered_tool_calls`。沿用现有本地 HTTP 模拟服务，分别返回三个同名发送、交错的 send/watch/send、仅普通文本。断言模型请求数各为 1，解析出的名称、ID、顺序、参数与响应相同，纯文本产生 0 个调用。先运行 `cargo test -p rig-driver --locked one_completion_keeps_ordered_tool_calls` 复现差异。
- [ ] 改 `crates/chat-core/src/turn.rs` 和 `crates/rig-driver/src/lib.rs`。给 `ModelStep` 提供有序的 `calls: Vec<RequestedCall>`；元素含 `call_id`、工具名、参数解析结果，序号由位置得到。使用 Rig 返回的整个工具迭代器；排序以响应为准。未知工具和坏参数保留一项可诊断的错误，让其他合法项继续通过。缺失或重复的 ID 标记协议错误，无副作用；存储可用步骤内序号定位坏项。现有文本及 token 用量保留。
- [ ] 加一个供应商因输出长度截断工具列表的用例。读取供应商结束原因；标记 `incomplete` 并跳过该响应的外部写入。这样可以区分完整响应只有一个调用、返回被截断和驱动漏读。先使驱动测试和现有单发路径通过；任务 2 切换全部消费者后删除旧的单值字段及临时兼容逻辑。重跑上述用例及 `cargo test -p rig-driver --locked`。

### 2. 一个模型步骤可派发 N 个有序、可独立确认的动作

- [ ] 在 `apps/chatd/tests/gateway.rs` 增加 `one_completion_dispatches_three_sends`。从真实 v1 WS 送入一次 wake；模拟模型只允许被调用一次；收到每个 `action` 便回对应 `result`。验收为三帧、三个不同的整数 ID、同一会话、文本顺序一致、数据库三条成功、一天只用一次云额度。另测仅返回一条、两条内容相同但 ID 不同、同一步 send/watch/send。命令为 `cargo test -p chatd --locked --test gateway`。
- [ ] 新增 `crates/chat-core/migrations/0002_ordered_actions.sql`，在 `inbox.rs::open` 加事务化迁移版本管理。旧库在每次打开时执行 0001，尚无迁移账本；覆盖空库、已有 0001 库以及连续打开两次。将旧 actions 迁入含独立 `action_id INTEGER PRIMARY KEY`、原回合、步骤、序号、调用 ID、目标、参数与状态的表。迁移的旧行保留原 `event_seq` 作为旧动作 ID，状态与 payload 原样保留，补稳定的旧调用标识；新行由 SQLite 分配 ID。保存所有工具请求的最小元数据，按 `(turn_id, step_no, ordinal)` 唯一，合法调用 ID 也在该步骤内去重。
- [ ] 改 `inbox.rs`、`turn.rs`、`apps/chatd/src/{worker.rs,gateway/mod.rs}`。同一事务内持久化本步决定、所有调用和待发动作，完成提交后才逐条派发。将只可调用一次的 `FnOnce` 派发回调改为可复用接口。校验现有每条发送 16 KiB 上限及整轮 `turn.max_tool_calls`（默认 8）；超限项记录原因。有效调用按原始顺序执行，以每条回执推进。只有发送和设置关注等终结动作时，本轮就此结束。允许一轮零条、一条或多条发送；一段文本含换行仍是一条发送。
- [ ] 故障语义：写前持久化 `pending → in_flight`。成功为 `succeeded`；明确拒绝为 `rejected`；已尝试发送后丢回执为 `unknown`。为保留用户可见的发言顺序，一组连续发送中的第 2 条失败或未知时，保留第 1 条成功，第 3 条记 `skipped_predecessor`。重启只继续可证明尚未尝试、前序成功的 pending 动作；遗留的 in_flight 归入 unknown。回放同一已存步骤复用既有 ID 和结果。相同的入站事件重投只返回原收件回执。独立的本地工具或查询有自己的结果。将现有整轮 30 秒取消逻辑与逐动作超时分开，避免取消时已交付的动作被重新生成。
- [ ] 在 `crates/chat-core/tests/inbox.rs` 和网关测试覆盖旧库升级、第二条超时、重启和重复回执。对账日志至少有 `turn_id, step_no, requested_count, accepted_count, ordinal, action_id, status`；区分供应商返回数、实际发出数、平台确认数。日志断言不含三条正文。运行 `cargo test -p chat-core -p chatd --locked`。这一步完成即可单独交付多调用修复，无需业务端变更。

### 3. 默认人格、全量配置模板和示例命令

- [ ] 改 `config/default.toml`、`crates/chat-core/src/config/schema.rs`、`apps/chatd/src/main.rs`、`apps/chatd/src/worker.rs`、`crates/rig-driver/src/lib.rs`。增加 `[persona].system_prompt`，默认内容如下。可修改整段；拒绝全空值并保留有效快照。驱动每轮接收当前人格快照，系统消息同时携带宿主工具协议。只有显式发送才对平台发言，授权、路由和预算仍在宿主执行。

```toml
[persona]
system_prompt = """
你叫 Kira，说话自然、直接，有自己的好奇心。
先听清大家在聊什么。对方还在补充时可以等等；
有人已经答好了，你也可以只听。
记得自己说过的话。和熟人可以随意些，和刚认识的人先留点分寸。
需要替人办事时，先看结果，再告诉对方办成了什么。
"""
```

- [ ] `chatd config init` 用原标准路径写完整中文注释模板，重复执行保留用户原文件；新增 `chatd config example` 只向 stdout 打印同一模板，任意当前配置状态都可运行。模板列出 `config_version`、model（含注释的 base_url 示例、空模型名的效果和凭据环境变量名）、persona、server、budget、attention、turn、storage、logging 和 plugins。可选路径以注释示例保留系统默认路径。各字段注明默认值、单位、何时生效；工具上限、注意力参数随执行任务逐项接通并更新模板。插件扩展示例只写已注册插件。
- [ ] 在 `apps/chatd/tests/config_paths.rs` 测空目录初始化、旧 TOML 无 persona 自动补默认、重复 init、example 与模板一致、模板解析值等于 Rust 默认。另用字段清单测试模板覆盖可选键；默认值比较本身检不出漏掉的键。在模拟供应商测试中检查实际系统消息包含自定义人格；运行中更新后下一轮生效，无效配置继续使用旧值。运行 `cargo test -p chatd --locked --test config_paths` 与 `cargo test -p rig-driver --locked`。

### 4. 双向对话历史

- [ ] 新增 `crates/chat-core/src/context.rs`，在 `lib.rs` 导出，替换 `inbox.rs::recent_context` 只读入站的路径。产出 `TurnContext { scope, trigger, history, unread_batch, activity }`。历史条目带来源角色、参与者、会话、关联事件和先后顺序。入站用模型实际读过的事件；本机发言采用该作用域内已确认成功的出站动作；查询结果用 tool 角色且保留用途、来源与状态。同一内容只出现一次。以本地提交顺序组织新记录，旧库无精确交错时间时按事件序号及动作序号回放。沿用已有历史预算 8 条、16 KiB；一条过大时保留带标识的截断摘要，继续选取其他可容纳条目。
- [ ] `turn.rs` 提供面向完整上下文的模型入口，`rig-driver/src/lib.rs` 消费它。先允许 `unread_batch` 只有一条。历史与本步供应商 tool-call/result 对话分开编码，只有当前步已有对应 call ID 的结果才能作为协议工具回执。跨会话的 `activity` 只提供目标引用、未读数量等有权查看的摘要；任务 7 接通授权查询前，仅返回当前作用域。用户原话、插件资料和工具结果都作为数据进入模型。
- [ ] 在 `crates/chat-core/tests/attention.rs` 及 `crates/rig-driver/tests/provider.rs` 测“我给两个选项”→ Kira 发两个选项 →“刚才第二个是什么”。检查下一次实际模型请求包含前次成功发出的两条且顺序正确。失败或状态未知的出站不能作为已说的话，其他账号的同名会话不会混进来。运行 `cargo test -p chat-core -p rig-driver --locked`。

### 5. 按会话把未读合成一批

- [ ] 改 `inbox.rs`、`attention.rs`、`turn.rs`、`worker.rs`、配置与模板；新增迁移 `0003_conversation_batches.sql`。保存 Core 收件时间（毫秒）及 `turn_events(turn_id, event_seq UNIQUE)`；老回合补单条映射，老未读视为已等过窗口。新增可选事件字段 `conversation_kind = direct | group` 和 `delivery = immediate | conversational`，缺失时保留 v1 的 wake/interactive 快速处理。适配器上报普通私聊/提及时使用 `hint=interactive, delivery=conversational`；显式唤醒、按钮操作可立即处理。普通群聊使用 background，原有焦点、关注和主动预算继续决定何时有阅读资格。未识别会话类型采用群聊窗口。
- [ ] 为把所有日常消息都标为 wake 的现役客户端提供核心配置 `[attention].legacy_message_delivery`，取 `"as_hint"`（默认，维持旧语义）或 `"conversational"`。后者仅为缺省 delivery 且 kind 为 message 的即时消息套用静默窗口。background 的阅读资格不变，显式指定 delivery 的事件优先；按钮或其他非消息事件保持即时。测试旧客户端的一组三句在该选项开启后只产生一次调用，并在模板注释中说明用途。
- [ ] 将选择实现为可注入当前毫秒时间的本地函数。会话内按 seq 合并，初值 `[attention].direct_quiet_ms=1500`、`group_quiet_ms=3000`、`max_batch_wait_ms=6000`；到期取 `min(末条到达+静默窗口, 首条到达+最大等待)`，两种窗口均不得超过最大等待。首版每批最多 32 条；到达批量上限可立即处理。按会话选有资格的批次，紧急事件优先且同一 AI 同时只执行一轮。处理过的精确序号集合与结果一起提交；模型执行期间新到的消息保留给下一轮。后台额度为 0 时普通未关注聊天只入箱。
- [ ] `crates/chat-core/tests/attention.rs` 用受控时间测试 0/400/900 ms 连发三句，私聊 2399 ms 时模型计数为 0，2400 ms 时为 1，包含三句；持续输入至 6000 ms 也会读；两个同名会话分别处理。明确 wake 和旧客户端的实时交互跳过等待。模拟正在推理时入箱第 4 条；重启后第 4 条仍待处理。100 条纯后台事件、默认预算下新增模型请求数为 0。运行 `cargo test -p chat-core --locked --test attention` 和网关回归。

### 6. 等材料、保持沉默，以及发送前取消过时回复

- [ ] 扩展现有持久化 watch 与 `attention_watch`：沿用原 `actor, seconds`，增加可选的 `event_kind`，多个条件在同一作用域内全部满足才唤醒。例：对“等我发文件”返回等待此人 `attachment` 的决定，任务 2 记录该本地调用成功。条件匹配后批量读；过期只清除等待，另有待处理事项时才按注意力与预算调度。无需回复时结束回合，记录 `silent`。等待期间计时、重启与清理均消耗 0 云调用。
- [ ] 事件新增可选 `relates_to`（当前作用域内的原事件 external_event_id）；约定 `message.edit`、`message.retract`、`interaction.cancel`。在 `turn.rs` 派发每条待发写动作前，让 `inbox.rs` 以同一事务检查该批事件是否已被后到的关联事件更改，再决定进入 in_flight 或记为 `superseded`。撤回或取消可抑制剩余待发动作，已确认发出的保留。只有自由文本“算了”时，若同一发言人的直接跟进在生成期间到达，可将旧草稿和新话合并重评一次；记入正常预算，缺额度时暂缓发送。结构化修改后的新事件仍按正常收件箱处理。无关会话、群里其他人的无关信息不阻塞。最终检查之后已经出站的动作以平台回执为准。
- [ ] 在 `crates/chat-core/tests/attention.rs` 加受控模型暂停点，分别模拟等待附件、条件过期、生成中撤回、改口、无关插话及三条发送中途撤回。断言模型实际调用数、WS 实际写入数、已读集合与状态。验收用事件或测试时钟推进，避免测试依赖真实等待数秒。

### 7. WS 平台工具注册、发现与授权

- [ ] 在 `crates/chat-core/src/catalog.rs` 定义 `ToolSpec` 与目录，在 `apps/chatd/src/gateway/mod.rs` 消费。v1 的 `hello.tools` 字符串数组保持可用；新增可选 `capabilities` 对象数组，账号沿用 hello.accounts。每项含客户端内唯一的 id、category、description、input_schema、output_schema、effect（read/write）和简短 usage。重连时用已认证的新会话替换旧清单；执行前检查会话、账号、能力和授权。目录键含客户端身份，避免两个平台同名工具冲突。协议示例落在 `docs/adapter-protocol.md`。

```json
{"type":"hello","version":1,"accounts":["bot-b"],"capabilities":[{"id":"poll.get","category":"poll","description":"按编号查投票结果","input_schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},"output_schema":{"type":"object","properties":{"winner":{"type":"string"}},"required":["winner"]},"effect":"read","usage":"id 是本会话的投票编号"}]}
```

- [ ] 声明能力表示客户端能够执行。跨会话访问由宿主管理，按来源作用域、目标作用域和工具 ID 精确匹配。沿用 `clients issue/revoke`；为部署者增加 `chatd clients grant <from-label> <from-account> <from-conversation> <to-label> <to-account> <to-conversation> <tool-id>`、相同参数的 `ungrant`，将授权存入 SQLite。旧客户端的原会话 `message.send` 行为保留。允许模型知道哪些平台在线；模型只拿到已授权目标引用和简短动态。凭据、平台原始账号名单及未授权会话内容不会进入模型上下文。
- [ ] 对 Rig 暴露 `tools_find`，按目标、类别和查询词在本地筛选；结果返回有限的候选与用法，下一模型步骤只附所选工具的 schema。预选原会话常用工具可以直接用。每次请求含发现入口在内最多 `turn.max_visible_tools` 个；设为 1 时允许“先发现，下一步只给所选工具”。请求内记录供应商合法函数名和目录项的一一映射，调用按当次映射解析。发布后新增平台工具只改客户端清单。
- [ ] 在 `apps/chatd/tests/gateway.rs` 加两个客户端注册同名工具、撤销授权、重连接管、v1 只收事件/v1 单发、可见工具数限制的测试。结果只能由接到该 action 的授权连接认领。执行 `cargo test -p chatd --locked --test gateway`。

### 8. 通用工具执行、结果回送与插件钩子

- [ ] 将任务 2 的派发器扩展为工具执行器。WS `action` 保留既有 `action_id, account, conversation, tool, arguments`，`result` 兼容原 `ok: true/false`，可新增 `data` 或 `error`。例如 `{"type":"result","action_id":73,"ok":true,"data":{"winner":"周五"}}`。在核心校验声明的参数与结果 schema，错误按调用 ID 回传。平台错误文本和返回 JSON 以工具数据身份进入模型。沿用任务 2 的动作状态与重连规则。
- [ ] 每个模型步骤可请求多个相同或不同工具；按响应顺序调用。独立查询各自得到结果；需要先查投票再据此写回复时，在下一步骤提供带原 call ID 的结果。Rig 续步带上原 assistant 工具列表及各项结果，各请求最多匹配一个结果。工具参数错误回传该项错误；ID 不合法而不能构成供应商协议消息时，保存诊断并结束该步。只有发送/等待时直接结束；有查询或发现结果且预算足够才继续。每次调用模型前单独预留云额度，整轮合计执行现有 `turn.max_model_calls=4`、`max_tool_calls=8`。预算耗尽保留已有动作和结果，不再请求模型。
- [ ] 原生 Rust 插件使用同一目录与 `ToolSpec`，按总计划提供类型化 `attention.hints, context.extend, tools.filter, tool.before, tool.after, turn.finished` 接入点。批次选取、上下文组装、候选筛选和外部调用前都有真实调用点；钩子按优先级与插件 ID 排序，执行前钩子可拒绝，观察钩子失败不回滚已确认动作。复用当前 crate 边界，首个独立工具用测试插件验证注册；不要求平台加入 Rust workspace。
- [ ] 双客户端端到端脚本：A 唤醒 → 发现 B 的查询 → 同一步调用 B 的 `poll.get` 和一个本地只读工具 → 两个结果按各自 ID 回到模型 → 在 A 发结论。断言 3 次模型调用，B 收一次查询，A 收一次发送，本地工具调用一次。再测授权在发现与执行间撤销、B 断线、返回结果与 schema 不符、模型主动静默。增加阻止发送的测试插件，断言适配器写入数为 0。运行 `cargo test --workspace --locked`。

## 交付与接班

| 检查点 | 可以验收的用户体验 |
|---|---|
| 任务 1–2 | 模型在一次响应里真请求三个 send，WS 有三条独立消息；只请求一个也能在日志中确认原因 |
| 任务 3–4 | 新安装一眼能看到可改项；改人格下一轮生效；追问“刚才第二个是什么”能引用 Kira 真正发过的话 |
| 任务 5–6 | 一口气发三句只读一轮；明确操作仍即时；等待附件、沉默、改口和撤回均有可回放结果 |
| 任务 7–8 | 新平台能自述工具；同一轮可用多种工具，结果配对后再决定发言，额度和权限可验证 |

每个检查点运行 `cargo fmt --all -- --check`、`cargo test --workspace --locked`。最终加跑 `cargo clippy --workspace --all-targets --locked -- -D warnings`。云供应商实测属于可选体验抽样，确定性回归全部走本地端点；即使模型只选择一次发送，Core 也应忠实处理这一次选择。完成任务时在本文件勾选已实测的项目，并写下提交和下一条未通过的命令。

参考：[MaiBot 的批次阅读与按需工具](https://github.com/Mai-with-u/MaiBot/releases/tag/v1.4.9) · [AstrBot 的人格与群聊设置](https://docs.astrbot.app/dev/astrbot-config.html)。
