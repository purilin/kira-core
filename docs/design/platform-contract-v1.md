# Kira 平台协议 v1 · 下一批实现的冻结草案

**适用范围**　供 Core 和外部适配器独立实现、共同验收。已发布行为以提交 `0dab3b3` 的[接入协议](../adapter-protocol.md)和[媒体分块协议](../multimodal-protocol.md)为准。本草案定下下一批的字段名、作用域、方向与降级规则。新增能力以握手确认和契约测试通过为上线条件。模型输入类型、Rust 类型名和数据库列可以独立演进。

## 连接、身份与版本

外部客户端用现有 Bearer 令牌连接 `/v1/connect`，发送 `hello(version=1, accounts, tools?, capabilities?, media?)`。服务端回复 `hello_ack(version, client_id, ...)`。新增 `message_send:{parts?:bool,reply?:bool}`，属性缺省为 false；ack 回显双方可用的交集。只在声明 `tools:["message.send"]` 的连接上生效。新客户端收到旧 ack 时按文本发送能力工作。当前图像 WS 取流仍只传受支持的图像。后续音频原件传输需要单独协商类型、字节和时长限制。

路由键是已鉴权的 `client_id`、账号 `account`、会话 `conversation`。三个字段都是不透明字符串。发言人 `actor` 为该账号命名空间中的稳定标识。适配器能保证跨会话稳定时复用同一 actor，只有会话内身份时自行加命名空间。会员名、群名、用户名变化仅刷新显示。跨平台身份单独绑定；同名、头像和关系推断都不能用来选择另一个平台账号。

v1 扩展用可选字段。接受者忽略未知可选属性；未知内容段保留其位置和安全摘要；未知动作或未协商的主动效果返回拒绝。变更现有字段类型、含义或可靠性保证，另开大版本。工具的输入与输出继续使用当前支持的 JSON Schema 子集。

## 平台 → Core

| 字段 | 类型和约束 | 含义 |
| --- | --- | --- |
| type, kind | type 固定 event；kind 为字符串 | 基本事件为 message、message.edit、message.retract、interaction.cancel；有按钮或唤醒的接入端可上报 interaction 系列事件 |
| account, conversation, actor, external_event_id | 必填非空字符串 | external_event_id 在 client_id + account 内唯一，适配器负责复合编码；返回的 seq 是 Core 内部收件序号 |
| actor_name, conversation_title | 新增，可选字符串，分别至多 256 UTF-8 字节 | 供显示或呈现为文本，不能取代 ID、当作系统指令或改变授权 |
| conversation_kind | 可选 direct / group | 频道、讨论串以适配器可实际投递的会话为单位映射，未知类型不具备主动私聊资格 |
| hint, delivery | background / interactive / wake；immediate / conversational，可选 | 平台陈述输入信号。按钮和显式唤醒可立即处理，入站 receipt 只确认收件。模型在处理后仍可沉默 |
| sent_at_ms | 可选有符号 64 位整数，UTC Unix 毫秒 | 另存 received_ms。离线补发保留源时间；校验、回退与格式化适用于工具、历史、图片、主动联系 |
| relates_to | 可选字符串 | 对 message 表示回复的原消息，对 edit / retract / cancel 表示操作对象。引用当前会话内原 external_event_id；每个变化事件取得自己的新 ID |
| content | 必填对象 | 消息读 text 或有序 parts；交互事件使用有界对象，如 control_id 和值。仅投影已认识、已校验的字段 |

`content.text` 是旧式正文和整条消息的文字回退。只在有效段未提供正文时使用一次。消息有文字、图、文字时按原顺序呈现。引用是一条消息与另一条消息的关系。@ 是正文中有位置的内容段。入站提到机器人可以影响本地注意力；同名文字不会得到结构化提及的权限或效果。

| parts 中的 type | 字段和阶段 | 给模型什么 |
| --- | --- | --- |
| text | text:string；已发布 | 原文，沿用长度限制 |
| image | media_ref:string，mime?，size_bytes?；已发布 | 首先是同会话附件标识。按需打开或 inline 模式下由 Rig 发送校验过的图像 |
| mention | actor:string，name?:string；本批 | 标注对象的文字及局部稳定 ID。第一批只支持单人提及 |
| audio | media_ref:string，mime?，duration_ms?:int，transcript?:{text:string,source:"adapter_asr"或"platform"}；后续可选输入 | 有转写时标注“语音转写”和来源；缺失时标注“语音，暂无转写”。本地 ASR 插件可产生带版本的派生文本；在线 ASR 必须单独启用并计费 |
| file | media_ref:string，name:string，mime?，size_bytes?；后续可选输入 | 名称、类型和不可读状态。以后允许经授权的解析器提供限长、带页码或行号的片段 |
| 其他 | 可选简短文字回退；已有平台的贴纸可用描述或已授权的图片预览 | 未知段呈现为不可用。视频第一版采用附件说明或一张有出处的预览，富卡片采用适配器提供的标题与摘要 |

media_ref 只在所属客户端、账号、会话、事件和段位置上有效。原件保留在来源适配器或专用缓存。收到附件不会自动写入所有会话共用的工作目录。每个派生文本或预览记录 source_seq、part_index、源版本、转换器及状态。编辑使旧版本失效，撤回阻止以后打开或召回；处理中途变更在提交处复核。缺少一种处理器仅影响对应段。

## Core → 平台

模型提出动作，Core 绑定本轮来源并验证参数与目标，持久化后由网关派发。模型只看文本与图片，也可以用结构化参数表达行动。模型生成的一段正文和成功发送一条平台消息是两条不同记录。

| 动作 | 模型侧、线上参数与回执 |
| --- | --- |
| message.send | 模型侧 message_send 接受 text 或非空 parts 二选一，可带 reply_to。parts 首版限 32 段，支持 text、mention；非空回退文本至多 16 KiB。线上 arguments.text **总有**，网关据有效 parts 生成；开启 parts 时另附结构段。reply_to 取当前会话历史提供的适配器事件标识 |
| file.upload | 沿用 workspace.upload → file.upload，适配器获得 filename、size_bytes、download_path，凭当前连接权限领取短期票据。路径解析和共享目录策略归宿主管理 |
| 扩展能力 | 沿用固定 action 信封和 ToolSpec 的 id、category、input_schema、output_schema、effect、usage 等。把平台投票、成员查询等留在适配器；Core 只承担枚举、授权、参数校验、预算、回执和历史可见性 |
| 可选瞬时状态 | typing 延后单独协商，随推理结束或 TTL 清除。它没有聊天发送回执或长期记忆语义 |

**降级决策。** 无 parts 能力时，提及渲染为普通可读文本，适配器以纯文本模式发送，防止把回退文本再次当成群体提及或平台命令解析。无 reply 能力或源已过期时去掉引用、送正文。未知/跨会话引用不能触发跨会话查询或转发，记录原因。需求必须成功完成语义效果时使用有明确成功条件的扩展能力，例如文件上传；不支持返回 unsupported。工具如需更严格语义，以后只通过协商新增。

**消息 ID。** 入站和回复引用使用统一的 external_event_id 命名空间。新适配器可在成功 result 的 data.message_id 返回同规则编码的标识，并保存到平台原生 ID 的映射。Core 在本会话查证成功回执或原消息后才转交引用。原消息被删除后验证失败，适配器侧最终再次核对目标。出站的 action_id 专用于执行与确认，不用作平台消息 ID。

**回执与历史。** Core 为每次发送产生一个正整数 action_id；JS 客户端应使用可精确表示的整数，扩展到更大范围前须协商新编码。先提交 outbox 再派发。适配器按 action_id 去重，已知成功则复用上次回执。result 的 ok=true 代表平台已确认；ok=false 表示已知拒绝，可带结构化错误。已派发后断线或超时导致 unknown，写动作禁止盲重发。Core 保存请求内容、网关实际派发内容、降级原因和确认状态；平台再次改写时可协商扩展回执，只有取得证据才声称最终呈现。普通补充消息进入后续回合；显式取消、撤回、依赖失效按来源复查。所有普通发送统一经过历史、节奏与有序队列。

**错误。** 单条可解析事件失败返回现有 error + code，能提取合法标识时附 external_event_id。同连接下一条合法事件继续处理。存储暂不可用时适配器重试原 ID；格式错误应修正输入。媒体请求继续用 request_id，平台动作继续用 action_id。

### 双端联调样例（冻结目标）

同一个例子可在 QQ 群、支持回复的频道和内存适配器上运行，只需替换标识映射。下面每行是一帧；actor 与会话名均为示例。

```jsonl
{"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"],"message_send":{"parts":true,"reply":true}}
{"type":"hello_ack","version":1,"client_id":"client-a","message_send":{"parts":true,"reply":true}}
{"type":"event","account":"bot","conversation":"room","conversation_kind":"group","actor":"u1","actor_name":"小雨","external_event_id":"m42","kind":"message","hint":"interactive","delivery":"conversational","content":{"text":"@Kira 看这个","parts":[{"type":"mention","actor":"bot","name":"Kira"},{"type":"text","text":"看这个"},{"type":"image","media_ref":"pic-1","mime":"image/png"}]}}
{"type":"receipt","external_event_id":"m42","seq":42}
{"type":"action","action_id":73,"account":"bot","conversation":"room","tool":"message.send","arguments":{"text":"@小雨 这是陶杯吗？","reply_to":"m42","parts":[{"type":"mention","actor":"u1","name":"小雨"},{"type":"text","text":" 这是陶杯吗？"}]}}
{"type":"result","action_id":73,"ok":true,"data":{"message_id":"m43"}}
```

出站 mention 的 name 仅作回退显示，优先由 Core 从该会话已知元数据填入，未获得名称时使用稳定 ID。旧 hello 对应的第 5 帧只含 arguments.text。另一个夹具用音频段替换上例的图片，提供 transcript 并断言 Rig 收到标注来源的文字、零原生音频和零取图请求。一个无聊天界面的客户端只发互动事件，如需 UI 反馈可自行消费 receipt，业务结果另走显式能力。这样能够分别验收协议的最小接入面和可选功能。
