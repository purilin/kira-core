# Kira 平台接入

> Rust 外部平台适配器可直接依赖独立的 `crates/kira-protocol` 获取编译期强类型帧、能力声明和媒体分片编解码，详见 [使用 `kira-protocol` 开发 Rust 平台适配器](kira-protocol-rust.md)。

适配器连接 `/v1/connect`，HTTP 握手附 `Authorization: Bearer <token>`。可以在[管理台的「平台接入」](admin-api.md#平台接入)点击「接入新平台」并复制地址和令牌，也可以运行 `chatd clients issue <label>`。每个外部适配器使用独立令牌。连接后客户端先发 hello，再等待 hello_ack。平台凭据由适配器管理，模型凭据由 chatd 管理，参见[运行配置](architecture.md)和 [Google ACP](google-acp.md)。

适配器可在 `hello` 中声明 `"media":{"fetch":true}`，用 `content.parts` 上报图文并响应 Core 的按需取图。握手、分块格式和模型配置见 [多模态接入](multimodal-protocol.md)。

在 `hello` 增加 `"adapter_config":{"version":1,"scopes":["instance","account"]}`，协商成功后处理 `config.get`、`config.patch` 并回复 `config.result`，即可在管理台「平台接入 → 配置」编辑适配器设置。详见[适配器配置面板 v1](design/adapter-config-v1.md)和 [Python 示例](../examples/adapter/config_demo.py)。

连接建立后 Core 每 15 秒发送 WebSocket Ping。适配器应持续读取连接并响应 Pong，常见 WebSocket 库可以自动处理。连续 60 秒没有收到任何帧，或单次写入超过 5 秒，Core 会断开连接。动作发送还受该动作的剩余期限限制。断线时请先按 `action_id` 核对执行结果，避免重复发送。

## 接收和会话节奏

现有握手和动作格式继续可用：

```json
{"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"]}
```

如果一个登录账号下的 `actor` 在私聊和各群之间都稳定且唯一，可以在 `hello` 添加 `"actor_scope":"account"`。请在消息和 mention 段使用同一套 ID。Core 在 `hello_ack.actor_scope` 回显设置，并按 `(client_id, account, actor)` 合并关系图节点与识别群内熟人，已有记录也会生效。省略字段等同于 `"conversation"`。设置会为本次声明的账号保留，直到该账号收到新的声明。

已有的手动身份绑定仍可关联不同账号或平台。同一个账号内的 ID 若出现相互冲突的手动绑定，Core 保留各会话里的手动绑定，未绑定的会话使用账号内节点。普通会话记忆的可见范围、工具权限和主动联系资格继续按原规则处理。

`attention_focus` 可以选择当前会话和本轮已授权的目标。要从私聊按群名查找自己发言过的群，同一适配器账号需要声明 `actor_scope: "account"`，或为两个会话中的发言人显式绑定同一身份。仅有相同的会话内 ID 不会匹配。黑名单会话不会进入候选。关注只调整阅读时机。

```json
{"type":"event","account":"bot","conversation":"team","external_event_id":"42","kind":"message","actor":"alice","hint":"interactive","delivery":"conversational","conversation_kind":"group","content":{"text":"先等等，我再补一条"}}
```

`external_event_id` 在同一客户端账号内唯一。Core 持久化后返回 `receipt`。重送同一事件返回原 `seq`。适配器可以立即显示收件状态。

- 普通群聊可用 `hint: "background"`。它进入本地收件箱，由焦点、关注或主动预算决定阅读时机。
- 私聊或点到 Kira 的一般对话可用 `hint: "interactive"` 和 `delivery: "conversational"`。根据 `conversation_kind` 合并连续到达的消息。分类缺省使用群聊静默窗口。
- 显式唤醒和按钮等可用 `hint: "wake"`、`delivery: "immediate"`。旧客户端省略 delivery 时继续按原 hint 行为处理。旧客户端把所有普通聊天标为 wake 时，可在核心配置中把 `attention.legacy_message_delivery` 改为 `"conversational"`。
- 群聊请为同一会话内的用户稳定地上报 `actor`，可用 `actor_name` 提供当前昵称。用 `content.parts` 的 `mention` 段标明提到的发言者，并用 `content.reply_to` 引用同会话内的消息 `external_event_id`。Core 使用这些字段归属发言、提及和回复对象。
- 能上报撤回、编辑或取消的客户端可用 `message.retract`、`message.edit` 或 `interaction.cancel` 作为 kind，并在 `relates_to` 填原消息 external_event_id。Core 在派发前检查这些结构化事件。同一发言人的明确取消短语也会抑制尚未发出的回复。

```json
{"type":"action","action_id":73,"account":"bot","conversation":"team","tool":"message.send","arguments":{"text":"收到"}}
{"type":"result","action_id":73,"ok":true}
```

`action_id` 是独立于收件 seq 的全局整数。同次决策可产生多个发送，客户端逐个执行，并用原 action_id 确认。发送工具每调用一次产生一条平台消息。若平台确认某条失败，或发送后 Core 无法确认结果，同一步后续发送会跳过。已经发出的动作以平台回执为准。`[server].write_action_timeout_secs` 可热加载，范围 1–120 秒，默认 5 秒，适用于后续派发的普通平台写动作。平台读动作与文件上传分别使用自己的 10 秒和 120 秒时限。

私聊入站请标记 `conversation_kind: "direct"`。模型直接写给对方的完整最终正文，会走与显式 `message_send` 相同的队列和回执。普通闲聊、提问和工具查询后的回答都能投递，模型也可以选择留空。群聊和未标记类型的会话沿用显式发送。

### 选择阅读方式

会话类型、何时关注、是否等待分别由三个字段控制。适配器可以在同一条连接上逐次选择，也可以把同一会话的点击和文字分开投递。

| 场景 | conversation_kind | hint | delivery | Core 的处理 |
| --- | --- | --- | --- | --- |
| 聊天私信 | direct | interactive | conversational | 立刻进入候选，默认等停顿 1.5 秒后合读 |
| 普通群消息 | group | background | conversational | 等关注、聚焦、显式互动带入或后台巡检 |
| 群内叫到 Kira | group | wake | conversational | 唤醒并等待群聊停顿，默认 3 秒 |
| 桌宠按钮等独立操作 | direct | wake | immediate | 逐次提交，跳过合批与模拟打字 |

私聊的普通消息和互动就算带了 `background` 也会获得直接关注。群消息只改 `delivery` 仍可能等待关注。即时操作应同时设置 `hint` 和 `delivery`，并用唯一的 `external_event_id` 标识每次操作。重试同一次操作要复用原 ID。模型、额度和同会话排队仍会影响响应时间，模型也能决定不发消息。需要触碰反馈的客户端可以在本地立即播放动画。

关闭群聊巡检（`attention.group_observation_calls_per_day = 0`）后，适配器仍应正常转发普通群消息。Core 会在收到 `wake` 或 `interactive` 时，将唤醒前 5 分钟内的近期背景消息补入历史。它们与普通历史共用 `turn.history_items` 和 `turn.history_bytes` 上限。回合的 `event_seqs` 只列出处理的输入，单条唤醒的 `batch_size=1` 仍可能带有群聊上下文。

独立操作使用通用的 `interaction`，由平台描述具体语义。

```json
{"type":"event","account":"app","conversation":"main","conversation_kind":"direct","actor":"me","external_event_id":"op-23","kind":"interaction","hint":"wake","delivery":"immediate","content":{"type":"tap","summary":"用户轻轻碰了你一下"}}
```

Python 参考客户端可调用 `immediate_interaction("app", "main", "op-23", "me", "tap", "用户轻轻碰了你一下")`。普通文字仍可用 `chat_message(..., direct=True)`。文字任务在工具执行期间可以补读同一发言人的普通补充，例如保存附件时指定文件名。独立的即时互动不会这样补读。

### 平台场景说明

适配器可在 `hello` 中声明 `conversation_guidance`，例如说明平台的轻触、表情反应或引用习惯。每个字段为可选字符串，上限为 512 UTF-8 字节。Core 对超长字段返回 `invalid_conversation_guidance`，其中 `field` 指明对应的字段。

```json
{"type":"hello","version":1,"accounts":["bot"],"conversation_guidance":{"common":"轻触是用户发起的互动。","group":"引用对象见 reply_to。"}}
```

Core 只在来源适配器及其已声明账号的对话中提供该说明。私聊使用 `common` 与 `direct`，群聊使用 `common` 与 `group`，未标记类型的会话使用 `common`。说明以 `platform_guidance` 数据项进入模型上下文，带有平台来源。人格由 Core 配置决定，工具调用仍经过现有授权。适配器重连后使用新握手中的说明，省略此字段即可清除。

### 互动事件与自定义消息段

平台的按钮、轻触和表情反应可上报统一的 `kind: "interaction"`。子类型填在 `content.type`，展示文字填在 `content.label` 和 `content.summary`，均可省略。互动可以带与消息相同的 `content.parts`。

```json
{"type":"event","account":"bot","conversation":"dm","conversation_kind":"direct","external_event_id":"gesture-42","actor":"alice","kind":"interaction","hint":"interactive","delivery":"conversational","content":{"type":"reaction","label":"挥手","summary":"Alice 向 Kira 挥了挥手"}}
```

`delivery: "conversational"` 让互动与同一会话的消息合批。需要即时处理时用 `hint: "wake"` 和 `delivery: "immediate"`。在同一发言人的私聊中，Kira 可以直接写最终正文作为回复，也可以留空。涉及取消的事件用 `interaction.cancel` 并指定 `relates_to`。

遇到内置类型之外的内容段，可用 `{"type":"sticker","label":"挥手","summary":"小猫挥爪"}` 这样的结构。自定义段类型使用至多 64 字节的 ASCII 字母、数字、点、下划线或连字符。事件子类型、标签、摘要分别保留至多 64、96、384 UTF-8 字节。Core 将这些字段作为带来源的会话数据提供给模型。段的自定义字段仍由适配器管理。

## 声明平台工具

账号的工具描述通过可选的 `capabilities` 提供。重连可更换清单。模型从同一清单按分类查阅文档，取回操作引用后提交 JSON 参数。详见[平台 API 发现与调用](design/adapter-api-discovery.md)。

写工具可在 `capabilities` 中声明可选的 `activity_kind`。取值为 `published`（发布）、`commented`（评论）或 `reacted`（回应）。Core 收到成功回执后，按操作目标记录客观足迹。普通 `message.send` 由 Core 根据成功回执自动记录。

```json
{"type":"hello","version":1,"accounts":["bot-b"],"capabilities":[{"id":"poll.get","category":"poll","description":"按编号读取投票结果","usage":"id 为本群投票编号","input_schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]},"output_schema":{"type":"object","properties":{"winner":{"type":"string"}},"required":["winner"]},"effect":"read"}]}
```

每项工具 ID 在该客户端内唯一，允许字母、数字、点、下划线和连字符。输入 schema 为 object，输出可为任一支持类型。当前支持的 JSON Schema 子集包括 `type`、`properties`、`required`、`items`、布尔型 `additionalProperties`、`enum`、`description`、`minimum`、`maximum`、`minLength` 和 `maxLength`，支持嵌套。握手会拒绝不支持的 schema 或重复 ID。

平台声明的能力需要宿主授权。原会话 `message.send` 继续用 hello.tools 的字符串声明。以下命令允许 A 的一个会话查询 B 中的特定会话，`client-a` 和 `client-b` 是发令牌时的 label：

```sh
chatd clients grant client-a bot-a room-a client-b bot-b room-b poll.get
chatd clients ungrant client-a bot-a room-a client-b bot-b room-b poll.get
```

Core 在已授权能力中按平台、类别和查询词筛选，并返回操作引用。调用时，Core 从引用取回目标账号和会话，再验证 JSON 参数和授权。一次响应可以同时请求多种工具，回执依旧逐项关联：

```json
{"type":"action","action_id":74,"account":"bot-b","conversation":"room-b","tool":"poll.get","arguments":{"id":"p1"}}
{"type":"result","action_id":74,"ok":true,"data":{"winner":"周五"}}
```

失败用 `ok: false`，可附结构化 `error`。参数及结果各限 16 KiB。与返回 schema 不符的结果会作为错误传回模型。包含查询结果的续步单独消耗一次模型调用额度。模型只请求发送和等待时直接完成本轮。已保存的查询结果可用于重启后的续轮；先前确认的查询不会因此重复派发。

## 调试与原生工具

运行 `chatd config example` 查看完整模板。在 `[persona]` 修改 system_prompt，后续回合使用新值。日志以 `turn_id`、`step_no`、`action_id` 关联模型返回、实际 WS 派发和平台回执。

原生工具在宿主编译时通过 Rust `PluginRegistry` 注册。可以用 `[plugins.text]`、`enabled = true` 启用本地文本长度示例，修改该表后重启。插件提供入站注意力提示、上下文补充、候选过滤、调用前检查和结果观察。

## 表情与语音回复

同一条 `message.send` 支持可选的 `sticker` 或 `voice`。两项分别协商，按实际能力声明，并检查 `hello_ack.message_send`。缺省仍为原来的文字协议。声明收图、上传普通文件或支持引用都不会自动开启它们。

```json
{"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"],"message_send":{"stickers":true,"voice":true},"media":{"fetch":true,"attachments":true}}
```

- 允许收藏的入站表情可用 `{"type":"image","sticker":true,"media_ref":"opaque","mime":"image/webp"}`。需要提供原件下载能力 `media.attachments`。建议优先使用 image 段，模型能按看图策略理解内容。独立的 `type:"sticker"` 也可作为附件收藏。请仅对用户允许复用的图片标记。
- 需要朗读本轮短回复时，事件顶层传 `"prefer_voice":true`。合批以最后一条的偏好为准，所有发言人都需满足最低角色。服务配置和密钥由 Core 管理，见[语音与表情](admin-api.md#语音与表情)。
- 模型只会拿到本轮可用的选项。它可以选择表情编号，或在允许自主发语音时选择朗读。适配器只处理最终动作。

```json
{"type":"action","action_id":81,"account":"bot","conversation":"team","tool":"message.send","arguments":{"text":"晚安呀","sticker":{"id":7,"mime":"image/webp","size_bytes":8100,"download_path":"/v1/files/17d62d16-159d-4521-b5f9-1d9b67a99a4c"}}}
{"type":"action","action_id":82,"account":"bot","conversation":"team","tool":"message.send","arguments":{"text":"早点休息","voice":{"mime":"audio/mpeg","size_bytes":14321,"download_path":"/v1/files/11b9b49c-a017-4940-bebe-786eb92a5c3b"}}}
```

沿用下节下载协议。用当前适配器 Bearer 从同一网关取文件，禁止重定向，校验大小后按描述中的 MIME 处理。表情为 PNG、JPEG 或 WebP，最多 8 MiB，可有配文或单发。语音为 MP3，最多 5 MiB，`text` 为朗读原文与降级内容，语音成功时无需再发一条文字。平台若要求特定音频编码，由适配器转换。临时下载路径在回执、超时、断线后失效，不写入历史。

每个动作只回一次结果。成功示例为 `{"type":"result","action_id":82,"ok":true,"data":{"media_delivered":true,"message_id":"m82"}}`。下载失败或平台确定未发送时，如有可用文字，可发送文字并返回 `media_delivered:false`。单独的表情没有配文可退回，失败应回 `ok:false`。平台是否已经发送不明确时不要自动补发，避免重复。角色协议下还需复核授权与版本。

[Python 客户端](../examples/adapter/kira_client.py) 支持可选的 `send_sticker`、`send_voice` 异步回调，传入 `(account, conversation, arguments, bytes, action_id)`，返回消息 ID。客户端自动协商并下载媒体，回调收到的参数已移除下载路径。`chat_message(..., prefer_voice=True)` 可请求本轮优先语音。

## 上传共享文件

收到文件或图片时，适配器在 `content.parts` 的对应段提供 `media_ref`。例如 `{"type":"file","name":"作业.pdf","mime":"application/pdf","media_ref":"adapter-ref-42"}`。支持取原件的适配器在 hello 中声明 `"media":{"attachments":true}`，响应 Core 的分块请求。已支持 `media.fetch` 的适配器可以沿用原协议保存 PNG、JPEG 和 WebP。协商、限额和 Python 回调见[媒体协议](multimodal-protocol.md)。

模型用 `attachment_save({"id":"att_42_0","path":"作业/周一.pdf"})` 把当前会话的原件存进共享工作目录。Core 创建缺少的父目录，目标已存在时返回 `already_exists`。模型可以从消息或同会话 `history_search` 获得 ID，保存结果只有相对路径和字节数。启用角色模式时，保存同时受 Core 的 `workspace.save_attachment`、`workspace.write` 和适配器的 `media.fetch` 权限约束。

支持文件发送的适配器可在 hello 的 `tools` 中加入 `file.upload`。Kira 通过 `tools_find` 查找 `workspace.upload` 时，Core 会检查当前会话的适配器是否支持上传。严格角色模式还要求 `workspace.upload` 与 `workspace.read` 同时获准。使用适配器授权时，`authorization.standard` 需要声明 `file.upload` 的最低角色。

```json
{"type":"action","action_id":75,"account":"bot","conversation":"team","tool":"file.upload","arguments":{"filename":"report.txt","size_bytes":15,"download_path":"/v1/files/11b9b49c-be09-42a0-b6c7-fdf4709ebe63"}}
```

适配器用连接时的 Bearer 令牌，向同一网关发起 HTTP(S) GET，读取文件后上传到动作指定的会话。成功后发送对应 `action_id` 的 `result`。每次动作最多读取 32 MiB，适配器有 120 秒完成下载与平台确认。票据可以在动作结束前重取，动作结束、过期或连接替换后失效。回执丢失时适配器可用 `action_id` 核对已发送的结果。


## 参考客户端

仓库的 [Python 参考客户端](../examples/adapter/kira_client.py) 使用 aiohttp。它封装聊天与即时交互事件、图片分块和文件上传动作。平台实现消息发送，以及可选的图片解析和文件上传回调。连接重试时，由适配器保留尚无回执的事件，再投递相同的标识和内容。

新适配器可以用 `event_key(conversation, native_event_id)` 生成稳定标识。算法是把两个字符串编码为紧凑 UTF-8 JSON 数组，再用无填充的 base64url 编码并加上 `v1:`。引用、编辑及撤回沿用原消息的标识。已投递的消息保留原有标识映射。

`[attention].pace_replies` 默认开启，对使用 `delivery: "conversational"` 的普通聊天生效。Core 从上一条已确认发送的消息起计算下一条的间隔。普通补充消息进入后续回合，已生成的普通聊天回复继续排队。明确取消、定向撤回或来源图片失效时，Core 会复查待发动作。适配器继续收到独立动作并逐条确认。

### 消息时间

入站消息可附带 `sent_at_ms`，取平台原消息的 UTC Unix 毫秒。旧适配器可以省略。
Core 保留自己的收件时间并向模型标注时间来源。发送时间过于超前或缺失时，模型使用
Core 收件时间。离线补发允许携带原消息时间，排队和防重仍使用 Core 收件顺序。

### 引用、提及与展示名

握手可以同时声明 `"message_send":{"parts":true,"reply":true}`。以 hello_ack 回显为准。
支持后，`message.send` 在 `arguments.text` 之外可以带有序的 `parts` 和同会话的
`reply_to`。目前支持 `{"type":"text","text":"你好"}` 与
`{"type":"mention","actor":"u1","name":"小雨"}`，显示名可省略。适配器应按有序结构
发送，只有文本的动作按纯文本发送。支持引用的适配器可在成功回执里通过
`data.message_id` 返回与入站 `external_event_id` 同一规则编码的 ID。

入站可带 `actor_name`、`conversation_title`。事件被拒绝且 ID 可解析时，错误帧会附
`external_event_id`。语音段可携带 `transcript:{"source":"adapter_asr","text":"…"}`，
也支持 `source:"platform"`。模型会看到带来源的转写；没有转写时会看到语音占位。
参考客户端的可选 `send_structured` 回调接收完整的 arguments。

### 语音转写与文件摘录

音频和文件的原件由适配器管理。Core 可以显示可选的派生文字，路径、下载地址和二进制无须写进消息。音频用 `transcript:{"source":"adapter_asr","text":"会议延到十点"}`，文件用 `excerpt:{"source":"adapter","text":"讨论投票结果"}`。两类来源也可填 `platform`，表示文字由平台提供。文件段还可声明 `name`、`mime`、`size_bytes`，音频段还可声明 `mime`、`duration_ms`。适配器保留不透明的 `media_ref`。

Core 把派生文字限制在每段至多 1400 UTF-8 字节，继续按段数、当前回合和历史的总字节限制裁切。未提供可用文字时会呈现语音或附件占位。编辑替代旧版本，撤回原始消息同时使其编辑版本的转写和摘录失效。本会话的 `history_search` 可以检索这些派生文字。沉默入库不触发下载或转写，现有媒体拉取协议继续用于图像。需要自行运行 ASR 的适配器可以通过原生接入能力先取得文字，再按约定上报；Core 里的 ASR 供应商和音频拉取留待单独协商。

可用相同的 JSONL 帧验证任意语言编写的适配器。[支持编辑与撤回的附件样例](../examples/adapter/fixtures/attachment-text-v1.jsonl)

### 同会话的只读授权

`chatd clients grant-local-read LABEL ACCOUNT TOOL` 为这个适配器账号开放一个已知的只读工具。
每次执行时，来源与目标必须是同一个账号下的同一个会话，当前连接也必须声明该工具为
`read`。撤销使用 `ungrant-local-read`。其他作用域仍需要精确授权。模型用 `platform_docs` 查阅已授权的平台操作，并用 `platform_call` 调用。历史查询、公网搜索等本地工具可以在相关请求里直接提供，也可以通过 `tools_find` 查找。

### 用户角色

适配器可在 `hello` 声明 `authorization:{"version":1,"revision":"r1","standard":{"message.send":"guest"}}`，扩展能力各声明 `min_role`。角色由低到高为 `guest`、`user`、`admin`。平台为事件附加 `authz:{"role":"user","revision":"r1"}`。策略改变时发送 `{"type":"authz.changed","account":"bot","revision":"r2"}`，修订适用于当前连接的整个清单。

平台用户 ID 在机器人账号范围稳定时，声明 `actor_scope:"account"`，并在私聊、群聊中使用同一 `actor`。使用认证的 `client_id` 隔离平台，再以 `(account, actor)` 查角色。不要使用群昵称、群号或另一平台的同名 ID。身份记忆绑定不授予权限。若用户 ID 只在会话内稳定，请保留默认会话范围和会话内授权。

[Python 示例](../examples/adapter/kira_client.py) 对只需要同会话标准操作的适配器提供快捷配置。每个平台单独创建一份，示例只开放发送普通消息。平台扩展工具、跨会话操作或更细的群策略仍使用自定义授权回调。

```python
roles = AccountRoles({("bot", "42"): "admin"})
client = KiraClient(base_url, token, ["bot"], send_message, account_roles=roles)
```

不同角色或授权修订的消息会分开合批。平台漏报或修订过期时，Core 尝试用当前连接的 `core.role` 复核工具可见性，无法确认时按访客处理。有效的访客声明不会被以往私聊的管理员角色覆盖。

Core 发 `authz.check` 时，`check` 对象包含来源、请求的发言人数组、目标、操作、参数和动作号。判断整组发言人，返回最低角色及交集许可。空发言人数组表示 Kira 主动执行。查询宿主工具角色使用操作 `core.role`。此时 target 与 origin 相同，不会传递内部工具参数或把 host: 服务当成平台目标。适配器回复 `{"type":"authz.result","request_id":"同一请求ID","role":"user","allowed":true,"revision":"r2"}`。角色模式的 `action.authorization` 带来源、主体和修订，适配器根据实际参数在执行前再次检查。宿主管理员可在 `[permissions.internal]` 启用 `mode="roles"`，通过 `min_role` 和 `trusted_role_ceiling` 两个子表管理本地工具。

同一批消息的注意力、记忆和主动联系内置工具共用一次 `core.role` 查询。媒体、跨会话和出站操作各自复核。跨会话目录筛选最多并发四个操作，总等待上限三秒。适配器可按 `request_id` 乱序回复。超时或拒绝的操作不会进入本轮目录。

角色模式的 `authorization.routes` 可声明最多八个允许访问的目标，每项包含 `client_id`、`account`、`conversation`。两端均启用角色模式时，由双方分别确认该目标与操作。同一连接的 `authorization.conversation_results` 可列出允许结果进入群聊上下文的能力 ID。

适配器取得参与者对该事件的明确同意后，可以在事件顶层声明 `share_memory: true`。只有所有引用证据都带这个标记，情景摘要才可供其他会话按当前话题召回。缺省只在原受众内召回具体经历。撤回或编辑会使旧证据和派生摘要失效。

## 关键词唤醒与会话黑名单

`[attention].wake_keywords` 是群聊唤醒词列表，默认留空。Core 对标记为 `group` 的消息匹配正文及前 32 个消息段中的文本段，按大小写不敏感的子串匹配。命中时提升为 `wake`，可以打断群聊休眠。默认保留合批节奏，适配器显式声明的投递模式继续生效。

管理员可在网页的「配置 → 回复与注意力」按平台、账号和会话勾选黑名单。勾选即时停止该会话的新回合并清理待办。Core 继续保存事件和返回收件回执。取消勾选后由新事件恢复处理。已经送达适配器的操作仍以平台回执为准。

## 回合结果通知

需要结束动画或区分合读和沉默时，在 `hello` 里加 `"turn_status":true`，检查 `hello_ack.turn_status`。也可向 Python 客户端的 `run` 传入异步回调 `on_turn_status`。未声明的适配器不接收此帧。

```json
{"type":"turn.status","account":"app","conversation":"main","turn_id":23,"event_seqs":[23],"delivery":"immediate","read_reason":"wake","outcome":"silent","reply_count":0}
```

- `receipt.seq` 表示收件成功。用 `event_seqs` 对应同轮所有收件编号，`turn_id` 是触发这一轮的事件编号。
- `delivery` 为这一轮实际的处理节奏。`read_reason` 是触发原因，取值有 `wake`、`interactive`、`private`（私聊自动提升）、`watched`、`focused`、`observation`。旧记录可能缺失。
- `outcome` 是回合结果，如 `silent`、`waiting`、`action_recorded`、`provider_failed`、`incomplete`。`reply_count` 只计算本轮生成的标准消息发送动作。平台收到 `action` 后仍要逐个返回 `result`。工具动作也可能产生 `action_recorded`，最终送达以动作回执为准。
- 通知限于来源适配器和账号，在回合结束时尽力发送。它与动作帧之间没有固定先后顺序，不需要确认，断线或拥塞时可能丢失。仅入库、黑名单或仍在排队的事件可能没有回合。客户端应允许超时清除本地等待状态，不要为等待结果而重复投递。

## 私聊处理状态

适配器在 `hello` 里可选声明 `"processing":true`。确认 `hello_ack.processing` 后才能依赖此能力。未声明时不会收到新帧。直接私聊的每次非主动模型调用开始和结束时，Core 尝试向来源连接发送下列状态。

```json
{"type":"processing","account":"bot","conversation":"room","external_event_id":"e1","active":true,"ttl_ms":45000}
{"type":"processing","account":"bot","conversation":"room","external_event_id":"e1","active":false,"ttl_ms":0}
```

适配器可据此展示「正在处理」，按账号、会话和触发事件 ID 匹配。不需要回执，不产生动作。每次工具续轮可再次开始处理。模型仍可选择沉默，调用失败也会结束状态。通知允许丢失，收到结束、连接断开或 TTL 到期时应清除展示。

## 客户端内置命令

Core 可在 `hello_ack.commands` 中声明宿主提供的内置命令清单（若宿主未注册任何命令则省略该字段，旧适配器可安全忽略）：

```json
{
  "type": "hello_ack",
  "version": 1,
  "client_id": "qq",
  "commands": [
    {
      "name": "sysinfo",
      "default_trigger": "/sysinfo",
      "description": "获取宿主系统基本信息、性能指标与运行时长",
      "min_role": "admin",
      "args_schema": { "type": "object", "properties": {}, "additionalProperties": false }
    }
  ]
}
```

适配器可根据各平台习惯决定触发方式（例如注册 Telegram/Discord 斜杠命令 `/sysinfo`，或在 QQ 拦截 `/sysinfo` / `#状态`），拦截后**无需上报普通 `event`**（不入收件箱、不消耗模型额度），直接发送 `command.invoke`：

```json
{"type":"command.invoke","request_id":"00000000-0000-0000-0000-000000000001","command":"sysinfo","account":"bot","conversation":"room","actor":"u1","args":{}}
```

Core 异步执行并返回 `command.result`（按 `request_id` 关联，可能与其他帧乱序到达）：

```json
{
  "type": "command.result",
  "request_id": "00000000-0000-0000-0000-000000000001",
  "command": "sysinfo",
  "ok": true,
  "summary": "[sysinfo] kira-core v0.1.0\n系统: ...",
  "data": { "system": {}, "metrics": {}, "uptime": {}, "degraded_fields": [] }
}
```

- `summary` 是可直接回复给用户的纯文本；`data` 是结构化 JSON，方便适配器做富文本/卡片/设备屏幕渲染。
- **鉴权与防越权**：当命令声明 `min_role` 高于 `guest`（如 `sysinfo` 默认 `admin`）时，外部适配器必须启用 `authorization` 并在 `command.invoke` 中携带 `account`、`conversation` 与 `actor`。网关会先下发 `authz.check`（`operation` 为 `"command.<name>"`，例如 `"command.sysinfo"`），校验 `decision.allowed && decision.role >= min_role` 后才执行；未启用角色模式或缺少调用者上下文时一律拒绝。
- **防死锁**：适配器发送 `command.invoke` 后不要阻塞主读循环，需持续响应网关下发的 `authz.check`。
- **错误响应**：执行失败或鉴权拒绝时返回 `ok: false` 与结构化 `error`：
  ```json
  {"type":"command.result","request_id":"00000000-0000-0000-0000-000000000001","command":"sysinfo","ok":false,"error":{"code":"forbidden"}}
  ```
  常见 `error.code`：`commands_disabled`、`unknown_command`、`invalid_arguments`、`invalid_account`、`invalid_conversation`、`busy`、`unauthorized`、`forbidden`、`authz_unavailable`、`timeout`。
