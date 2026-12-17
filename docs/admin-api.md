# Core 管理接口 v1

`[admin].listen` 配置独立的 loopback 监听，例如 `127.0.0.1:4711`。省略时关闭。
启动时设置 `CHATD_ADMIN_TOKEN`，用这一个令牌登录网页即可查看和编辑。已有的 `CHATD_ADMIN_READ_TOKEN`、`CHATD_ADMIN_WRITE_TOKEN` 仍可使用，便于旧部署升级。
令牌至少包含 32 个可见 ASCII 字符，通过 `Authorization: Bearer <token>` 传递。专用监听与适配器端口分别认证。
浏览器写请求与 Web Chat 使用同一项来源检查。HTTP 和 HTTPS 均可使用，反向代理需要保留浏览器请求的 Host（含非默认端口），并在代理上强制 HTTPS。Core 不使用 X-Forwarded-Host 放宽检查。管理响应禁止缓存。

## 浏览器管理台

启用管理监听后，访问 http://127.0.0.1:4711/admin/。页面由 chatd 随二进制提供，无独立前端服务。首次打开时输入管理令牌。勾选「在此浏览器保持登录」后，浏览器会按站点保存令牌并在重新打开时校验。断开连接会移除已保存的令牌。关闭此选项可只在当前页面使用令牌。

管理台支持浅色与深色主题，浏览器会记住选择。按 Ctrl + K 或 ⌘ + K 搜索页面、设置名称或配置键，用方向键选择并回车打开。手机端通过左上角按钮展开导航。

在「配置 → 全部权限」查看绘图、语音、网页、工作区、工具白名单与适配器上限。可用 `permissions.internal.mode` 切换授权方式。两个角色表 `permissions.internal.min_role` 和 `permissions.internal.trusted_role_ceiling` 在 schema 中为 `object`，以完整对象替换，键为工具 ID 或适配器 ID（点号按字面处理），值为 `guest`、`user` 或 `admin`。网页阅读的授权勾选和门槛在同一处。明确设置网页门槛时会同步已有的 `web_fetch` 条目，不会自行开启未获授权的工具。

回合详情的 `reported_roles` 按 `event_seqs` 排列，未声明时为 `null`。这是消息入站时的角色，执行时仍需复核。用 `client_id` 对照工具权限中的信任上限。在线适配器的 `actor_scope` 描述 ID 范围，`roles` 表示是否支持角色核验。

「配置 → 常用设置」提供模型、人格、回复等待、群聊唤醒、主动问候、每日用量、语音、画图和授权的快捷入口。有草稿时首页会注明。桌面端点分类展开具体任务，窄屏从下拉框直接跳转。打开「参数与默认值」可查看配置键、数值范围、默认值和恢复按钮。「只看非默认值」比较编辑中的值与内置默认值，忽略模板里写明但仍等于默认值的设置。

修改可以跨页保留。点击底部「查看修改」核对待保存的字段，再点「保存配置」写入 TOML。若提示等待时间或调用额度冲突，可点击提示直接修正。切换供应商后，不适用的草稿不会提交。密钥和收藏在各自的表单单独保存。勾选黑名单立即生效。「生效详情」展示磁盘修订、生效修订、等待加载或等待重启。发生版本冲突时，可以加载磁盘内容并保留草稿，然后重新确认保存。配置项在编辑或等待加载时显示当前生效值，默认值可以展开查看。核心人格可以查看原文、直接编辑或恢复默认。Google ACP 的 Gemini API Key 和 OpenAI 兼容绘图密钥可分别在网页保存，管理台只显示认证来源。

「工具与服务 → 工具状态」展示 `GET /admin/v1/config` 中的 `tool_status`，包括工作区生效状态、搜索密钥是否设置、虚拟终端的只读命令名和整理命令名和内部授权模式。接口不会返回搜索密钥。可编辑字段见[本地工具](local-tools.md)。会话并行数在「系统运行 → 回合限制」设置。工具白名单与平台角色上限在「身份与权限」设置。配置 schema 的 `reload` 区分热加载和重启生效。

图像生成页配置独立供应商、开关、每日额度和最低角色。`GET /admin/v1/config` 的 `image_generation_usage` 返回 UTC 日期、已占用次数和工作区开关状态。通过 `GET /admin/v1/images/credentials` 查看图像 API Key 的来源，写令牌可用 `PUT` 保存 `{"api_key":"…"}`，或用 `DELETE` 移除已存密钥。三个接口都支持可选查询参数 `base_url`，与当前生效地址不匹配时返回 409，避免旧页面误改另一服务的密钥。详见 [图像生成](image-generation.md)。

「回复与注意力」展示私聊、群聊巡检和即时交互的触发条件。调节 `attention.legacy_message_delivery` 只影响未明确指定投递方式的旧客户端。聊天体验使用当前生效的设置。

`GET /admin/v1/status` 的 `budget` 包含用量、上限与重置时间，也可独立请求 `GET /admin/v1/budget`。回合详情 `GET /admin/v1/turns/{id}` 保留 `action_ids`，增加同序的 `actions` 与工具续轮标识 `continuing`。首个模型请求的 `read_reason`、`delivery` 和每步的 `started_ms` 从数据库版本 39 开始记录，老回合没有这些字段的历史值。收件至开始请求的时间包含等待、排队与上下文准备。

回合调试页按平台或会话筛选，可输入入站事件 ID 查看仍在等待的事件或跳到已经生成的回合。回合详情提供工具调用、动作回执状态和 token 用量，可展开或复制元数据 JSON。运行概览展示待处理事件、出站队列、模型额度与在线适配器。聊天曲线支持 24 小时、7 天和 30 天，按平台、账号和会话筛选。选择时段后可以跳转到对应的回合列表。运行日志支持按级别、模块、事件关键词、时间和关联会话筛选。

记忆库按原始记录、近期上下文、长期记忆、人物与关系、主动联系和核心设定组织，支持按平台、会话、发言人和关键词筛选，并可追溯到源事件。用写令牌编辑情景摘要、主题、重要程度或事实内容，保存时核对修订。聊天原文和成功发送的回复保留为只读记录。记忆正文通过独立的管理接口读取，原有元数据接口提供排障所需的状态。

关系图谱按平台与会话区分图中的节点。可以拖动与缩放画布、点选节点聚焦邻接关系，也可用列表选择。写令牌可以从私聊情景添加关系、修改关系对象和描述，以及停用关系。原始情景、事件和编辑审计继续保留。


## 平台接入

用可写管理令牌登录，打开「平台接入 → 接入新平台」，给适配器起一个唯一的名称。复制 WebSocket 地址与新令牌，填到对应的适配器中。适配器应使用 `Authorization: Bearer <令牌>` 连接，按[接入协议](adapter-protocol.md)发送 hello。同一适配器可以声明多个账号，独立进程要分别签发。同一身份重新连接会替换旧连接。

- 地址来自 Core 实际监听的适配器端口，可用于同机接入。跨设备部署应使用可达且受保护的 WSS 网关。不要把管理令牌填给适配器，也不要把接入令牌拼进网址。Python 参考客户端的 `base_url` 填 HTTP(S) 源地址，省略 `/v1/connect`。
- 弹窗只显示一次令牌。弹窗开启期间最多检查一分钟连接状态，握手成功后显示在线账号数。关闭后可随时刷新列表。检查结束不影响令牌有效性。Core 只保存摘要，管理台不把适配器令牌写入本地存储。
- 换机、泄露或遗失令牌时用「更换令牌」。旧令牌失效，现有连接断开，原客户端 ID、关联的历史和授权保留。只在永久移除适配器时使用「撤销」，会删除接入身份和关联授权，重新创建同名客户端也会分配新 ID。
- 也可以继续使用命令行。名称不超过 80 个字符，不能包含控制字符，`Kira Web` 为内置客户端保留。

### 编辑适配器配置

打开「平台接入」，在已连接适配器旁点「配置」。如果按钮不可用，请确认适配器在线、已实现 [adapter_config v1](design/adapter-config-v1.md) 并重新握手，随后刷新列表。只读管理令牌不可读取或修改这些设置。

可选择整个适配器或某个账号。页面按适配器提供的分组列出字段，支持搜索、条件显示、表格、恢复默认和单独更换密钥。保存时核对改动，成功后从适配器重新读取，按字段区分实时生效、重连生效和重启生效。Core 不会重启适配器。冲突时草稿仍在，重新读取会放弃草稿。收到“结果未知”时请核对保存值，避免重复提交。

`GET /admin/v1/adapters/{id}/config` 返回快照和 ETag。对同一路径 `PATCH`，用 `If-Match` 带上 ETag，正文只传改动项。账号配置的两次请求都必须附加相同的 `?account=...`。变更写回适配器，不会修改 Core 自己的 TOML。

### 接入凭据接口

| 管理端请求 | 行为 |
| --- | --- |
| `GET /admin/v1/clients` | 读权限。返回 `url` 和 `items`，包括离线的外部适配器。条目含 id、label、online、account_count，离线时账号数为 null。 |
| `POST /admin/v1/clients` | 写权限。提交 `{"label":"home"}`，返回 id、label 和 token。重名 409，名称无效 422。 |
| `POST /admin/v1/clients/{id}/rotate` | 写权限。返回 id 和新 token。 |
| `DELETE /admin/v1/clients/{id}` | 写权限。返回 id 和 revoked。内置网页客户端及不存在的 ID 均返回 404。 |

## 网页搜索和聊天密钥

在「配置 → 常用设置 → 网页搜索与密钥」填写 Brave Search API Key，点击「保存密钥」。如果「搜索公开网页」还没打开，打开后再点「保存配置」。只阅读指定链接无需搜索密钥。搜索状态显示当前密钥最近一次实际请求的时间和结果，点击「刷新状态」只读取本机状态。缓存命中不会计为新请求，重启或更换密钥后清空状态。

在「配置 → 模型与人格 → 模型」选 OpenAI 兼容，核对服务地址，再保存对应的聊天密钥。兼容端点优先使用服务器上的 `model.base_url`，其次为 `OPENAI_BASE_URL`，默认使用 OpenAI。切换完整地址后会改用该地址单独保存的密钥。管理台不会把已保存的密钥自动复制到新地址。Google ACP 可使用账号登录或 Gemini API Key。已保存的登录信息不能证明远端授权仍有效，可用「刷新可用模型」检查。

`GET /admin/v1/services/web-search` 和 `GET /admin/v1/services/openai` 仅允许读写令牌，返回 `origin`、`binding`、`source`、`saved`、`environment`、`secure` 和 `last_check`。不会返回密钥、完整接口路径或搜索内容。向同一路径 PUT 提交 `{"binding":"上次读取的绑定标识","api_key":"新密钥"}`，明确传空字符串移除本机密钥。绑定发生变化会返回 409。仅可为 HTTPS 或本机回环 HTTP 地址保存密钥。

密钥单独保存，下一次调用生效。数据库旁的 `.service-<摘要>.key` 文件权限为 0600，备份时应按敏感文件处理。优先使用本机保存的密钥，移除后自动回退到进程的 `BRAVE_SEARCH_API_KEY` 或 `OPENAI_API_KEY`。环境变量由服务器管理，仍按进程范围生效。要停用搜索请关闭搜索开关。

## 语音与表情

在「配置 → 语音与表情」启用语音、选择供应商，保存配置后再保存对应的 API Key。可在同页或「聊天体验 → 场景设置 → 语音试听」直接合成一段话。试听绕过聊天模型，使用真实的合成额度。勾选「优先语音回复」可测试整个适配器链路，播放器不自动播放。

| 服务 | `tts.provider` | 默认模型 | `tts.voice` | 可选环境变量 |
|---|---|---|---|---|
| [Fish Audio](https://docs.fish.audio/features/text-to-speech) | `fish_audio` | `s2-pro` | 声音模型的 `reference_id`，可省略 | `FISH_API_KEY` |
| [OpenAI](https://platform.openai.com/docs/guides/text-to-speech) 兼容 | `openai` | `gpt-4o-mini-tts` | 默认 `coral` | `KIRA_TTS_OPENAI_KEY`，仅默认地址 |
| [ElevenLabs](https://elevenlabs.io/docs/api-reference/text-to-speech/convert) | `elevenlabs` | `eleven_multilingual_v2` | 必填 `voice_id` | `ELEVENLABS_API_KEY` |

默认关闭。详见 [配置示例](../config/default.toml) 的 `[tts]`，可热加载。自定义 OpenAI 兼容服务填含版本路径的 `base_url`，要求 HTTPS 或本机 HTTP。密钥单独保存在数据库旁的私有文件中，按服务与地址隔离，优先于环境变量。只向合成服务发送待朗读的正文和合成参数，请使用可信供应商。对外使用时应向用户说明声音由 AI 合成。

默认只响应适配器请求的语音偏好。开启 `automatic` 后模型也能选择短语音。仅朗读最多 500 字的普通文字，引用、提及、表情及超长回复保留原形式。聊天合成要求适配器声明语音能力，并满足 `min_role`，默认 user，未声明角色视作 guest。角色模式还受受信角色上限约束。默认每天 30 次，按 UTC 日重置。请求发出即计入，供应商失败也可能计数。合成遇到超时、无额度等情况自动保留文字。

### Fish Audio 朗读标记

只要本轮允许语音，Core 就会按当前 Fish Audio 模型加载[朗读标记](https://docs.fish.audio/developer-guide/core-features/emotions)的常用子集和示例。无需修改人格，可以在「提示词分层 → 发送方式与工具阶段」查看。模型自行决定是否加语气，不额外发起模型请求。

- 默认 `s2-pro` 和 `s2.1-pro` 用方括号，例如 `[chuckling]猜猜看？[break]是我呀。`。
- `s3-pro` 和 `drama-3` 还可以给局部文字加成对标签，例如 `我有个<whisper>小秘密</whisper>。`
- 旧版 `s1` 用圆括号，例如 `(whispering)晚安。(break)好梦。`。未知模型只使用普通文字合成。

模型调用 `message_send` 时，`text` 是聊天正文，`voice=true` 时可另附 `voice_script`。朗读稿去掉标记后必须与正文逐字相同，含标记最多 500 字。格式不符、超长或合成前切到不兼容的模型时，改用正文合成。适配器仍接收原有的文字与语音附件，合成失败时只发正文。管理台手动试听直接合成输入内容，不经过聊天模型。

### 表情收藏

开启工作区后，在聊天面板选图并勾选「允许收藏为表情」，可让模型用 `attachment_save` 一并保存用途。聊天收藏限原会话，原消息撤回或编辑后不再推荐。已有表情可由管理员按工作区相对路径和用途手动导入，**手动导入的图对所有支持表情的会话共享**。每轮仅从本会话与共享收藏各最近 128 张中选至多 3 个编号和说明，依据用途、话题和最近使用记录筛选。模型自行判断是否使用，无额外模型请求。成功使用后冷却 10 分钟，发前校验文件指纹，移除收藏保留原文件。不会自动扫描或分享其他图片。

管理 API 使用与其他管理操作相同的令牌。除查询语音状态外均需写权限。

| 请求 | 数据 |
|---|---|
| `GET /admin/v1/tts` | 当前服务、密钥来源、绑定标识 `binding`、可用状态、当日用量与上限 |
| `PUT /admin/v1/tts` | 传 `binding` 和 `api_key`，空字符串清除本机密钥 |
| `POST /admin/v1/tts/preview` | 传 `binding` 和 `text`，返回 `audio/mpeg` |
| `GET /admin/v1/stickers?before=42` | 按编号降序，每页至多 40 条。首屏省略 before |
| `POST /admin/v1/stickers` | 传 `path` 和 1 到 96 字的单行 `description`，返回共享收藏编号 |
| `DELETE /admin/v1/stickers/{id}` | 按编号移除，返回 `changed` |

## 聊天体验

在概览点击「开始聊天」，或访问 `/admin/#chat`。需要管理写权限，首次进入时网页会自动注册并连接 `Kira Web`。只浏览其他管理页面不会启动这个适配器。

**这是实际运行的 Core。** 消息进入独立的网页会话，使用当前模型、额度、记忆策略和工具配置，可能更新记忆或操作共享工作区。未配置模型时仍可收件。需要隔离测试时，请使用独立的配置、数据库和工作目录。

- 私聊和「星光小组」分别保存草稿。群内可以用「我」「月白」「星野」发言。角色按账号内的发言人设置，普通用户和管理员可以使用附件和表情，访客可以发言、查成员。Core 本地工具仍按宿主配置授权。
- 网页私聊默认「自然对话」，群聊默认「后台阅读」。会话标题下方可切换方式，两种会话都可以测试「即时交互」。自然对话模拟直接互动，按当前静默窗口合读。手掌按钮让下一条消息明确唤醒，群内 @Kira 也可唤醒。后台阅读提示会显示巡检是否启用。
- 选择「即时交互」后可模拟轻触、唤醒、长按或输入自定义操作。操作不会提交输入框中的文字和附件。场景设置的「适配器接入参数」可查看下一次投递使用的字段。详见[阅读方式](adapter-protocol.md#选择阅读方式)。
- 回车发送，Shift + 回车换行。普通消息旁可引用、编辑、撤回。互动可引用或取消。已送达的回复仍会保留。
- 图片支持 PNG、JPEG、WebP，文件可以通过选择、粘贴或拖入添加。按握手限制发送，单个页面最多暂存 64 MiB 的本地附件。Core 按需请求原件，能否看图取决于模型和读取模式。Kira 发回的文件需要手动点击下载。
- 「试试平台能力」只填入输入框，由你确认发送。Kira 可以通过 `platform_docs` 发现 `room.info` 和 `message.react`，再用 `platform_call` 查询成员或添加表情。是否调用和是否回复由模型决定。
- 「事件流」保留当前页面两个会话最近 60 帧的摘要。点开可看截短的结构化数据，下载票据已隐藏。点击消息的收件编号可以直接跳到回合调试。收件只表示入库，查看动作及其回执才能判断是否送达。
- 切换管理页面时适配器继续在线，点击聊天标题下的状态可以断开或重连。新标签页进入聊天后会接替已有连接。刷新后可翻阅已存的对话摘要，较长文本会截断。角色选择、草稿、表情和浏览器持有的附件原件随页面销毁。已另存到工作区的文件不受影响。

### 网页适配器连接

管理端口上的 `POST /admin/v1/chat/ticket` 使用写令牌签发 20 秒内单次有效的票据。浏览器以 `kira.chat.v1` 和 `ticket-<uuid>` 两项子协议请求同源 `/admin/chat/socket`，服务端只协商第一项。握手后复用[适配器协议](adapter-protocol.md)，无需将管理令牌放入地址、事件或外部网关。

固定客户端为 `kira-web`，账号为 `kira`，会话为 `direct` 和 `group`，不声明跨会话路由。管理写令牌可通过 `GET /admin/v1/chat/history?room=direct` 读取最近一页，按 `next_before` 设置下一次的 `before`。每页最多 20 条，沿用历史查询的字节预算和撤回过滤。响应中的 `turns` 提供这一页相关的终态[回合结果](adapter-protocol.md#回合结果通知)，刷新后仍能区分已收件和已处理。`GET /admin/v1/chat/files/{id}` 只读取本网页适配器当前连接尚未确认且未过期的文件快照。外部适配器继续使用原有的连接和文件接口。

开发时可用 Node.js 22 或更高版本运行 `node --test crates/kira-web/tests/settings.test.mjs` 检查浏览器端的授权、消息回执和附件分块。部署不需要 Node.js。

## 管理接口与诊断

`GET /admin/v1/status` 可看待处理事件与出站队列。已知入站 seq 时先读
`GET /admin/v1/events/{seq}`，再根据 turn_id 查回合、工具状态和对应 action。
CLI 提供 `chatd inspect status`、`chatd inspect event ID`、`chatd inspect turn ID`
和 `chatd inspect action ID`，读取同一元数据。

配置字段列表由 `GET /admin/v1/config/schema` 返回。读配置后，用返回的
`ETag` 原样填写 `If-Match`。更新为扁平 JSON 对象，例如
`{"attention.pace_replies":false}`。字段用 null 可恢复默认值。
写入经过完整配置验证，成功后由现有热更新流程加载。`configured` 对应磁盘，
`effective` 对应运行实例。修订冲突为 412，需要重启时显示 `pending_restart`。
外部编辑工具与管理端应避免同时写同一文件。符号链接配置由外部生成工具更新。

写令牌可以从这两个配置快照读取核心人格原文。只读令牌没有这个字段，API 地址和环境凭据仍隐藏。

`GET /admin/v1/memory/catalog` 返回各记忆类别的数量。提供 `kind` 后返回单类别记录，
支持按平台 ID、账号、会话、发言人 ID 和关键词过滤。使用 `cursor` 读取下一页，
用 `archived=true` 包含仍存储的旧版本、过期和停用记录。每条记录包含来源事件、状态和按类型提供的元数据。
近期观察是对已保存消息的引用，可以用 `/admin/v1/memory/catalog/recent/{id}/uses` 分页查看引用它的回合。
平台与会话选择器使用 `/admin/v1/memory/scopes` 的游标加载更多会话。

记忆列表只返回来源、受众、时间和版本。遗忘、任务重试及身份绑定记录元数据审计。
用相同的 `person_id` 为同一人的私聊账号或群聊发言身份建立可撤销关联。每个身份用平台客户端、机器人账号、会话和发言者 ID 定位，Core 会核对该身份有已收到且仍有效的消息。管理界面可以从消息记录绑定身份，并从身份绑定列表解除。
群聊回合借此识别熟人，关系图谱将已绑定的身份绘制成同一节点。群里自动读取的画像来自当前群聊。
接口字段及状态码见 [OpenAPI](admin-openapi.json)。

`GET /admin/v1/events?after=ID` 提供带游标的 SSE。客户端也可用 `Last-Event-ID` 续读。
管理护栏要求在 fetch 流上附 Bearer 凭据。历史窗口有界，游标超出时收到 `reset`，
随后可重新读取快照。浏览器同时打开过多流会返回 503。

## 常驻提示与兴趣目录

- GET /admin/v1/memory/guidance 接受 client_id、account、conversation、actor 四个查询参数，返回最多 20 条修订。PUT 使用 identity、expected_revision 和 body。首次写入用 expected_revision 为 0，修改时使用当前版本。body 为 null 时停用。并发修改返回 409。
- GET /admin/v1/memory/labels 返回目录。PUT 接受 id、name、description、enabled、aliases。id 是稳定的 ASCII 标识，展示名和别名可用中文。POST /admin/v1/memory/labels/merge 接受 from 和 into，将旧关联和别名并入目标。
- CLI 提供 chatd memory guidance get|put JSON_FILE 和 chatd memory labels [put|merge JSON_FILE]。写入入口与现有管理权分离于平台接入令牌。

设置常驻提示的 PUT 请求示例，client_id 可从 chatd inspect event ID 的事件记录查到。

    {
      "identity": {
        "scope": {"client_id":"adapter-id","account":"bot","conversation":"dm-id"},
        "actor":"person-id"
      },
      "expected_revision":0,
      "body":"与我讨论代码时直接讲结论，必要时再展开。"
    }

通过管理配置或 TOML 修改 [memory].cross_conversation_search 可控制显式的全局记忆搜索。默认关闭，启用后模型可以查询 Core 保存的所有平台、账号和会话。该开关会向所有会话开放这项查询，也允许普通私聊带入最多两条近期本人群聊活动，字段仅为活动类型、时间和场景类别。


## 记忆库接口

- GET /admin/v1/memory/scopes 返回最近 300 个可供筛选的会话范围。返回客户端 ID、平台名称、账号和会话 ID。
- GET /admin/v1/memory/library 使用 kind（episode、fact 或 history）、platform（客户端 ID 或名称）、account、conversation、query、cursor 和 limit。返回有界正文、来源事件和编辑修订。history 含已确认的回复节选。
- PATCH /admin/v1/memory/library/{id} 需要写令牌。fact 接受 kind、value 和 expected_revision；episode 接受 kind、topic、summary、importance 和 expected_revision。
- GET /admin/v1/memory/relationships 支持平台、账号、会话和关键词筛选。POST 使用 episode_id、peer 和 relation 创建关联。PATCH /admin/v1/memory/relationships/{id} 使用 expected_revision 加 peer、relation 或 retire。修订过时或关系重复时返回 409。

## 聊天趋势与日志

- GET /admin/v1/activity 接受 days（1、7、30）、client_id、account、conversation、until 和 slot。返回各时间段的入站聊天消息数和已确认出站消息数、时间边界及活跃会话。时间戳为 Unix 毫秒。slot 从 0 编号，选中后活跃会话按该时段统计。
- GET /admin/v1/logs 接受 level、module、query、since、until、client_id、account、conversation 和 cursor。时间使用 RFC 3339，next_cursor 供翻页。只返回结构化的事件名、级别、时间、模块和可关联的记录。会话过滤仅匹配带关联记录的日志。
- GET /admin/v1/models/google-acp 使用 chatd 的服务账号读取 Antigravity 可用模型。接口不会发送聊天提示。

- GET /admin/v1/models/google-acp/thinking-levels?model=模型标识 查询指定模型会话的思考强度。返回默认档位 ID `current` 和可选档位 `items`（每项含 `id`、`label`），未提供此选项时返回 null 和空数组。查询不发送提示。
- GET /admin/v1/models/google-acp/credentials 返回认证来源。PUT 接受 `{"api_key":"..."}`，需要管理写权限，保存后即用于后续模型请求。接口只返回来源状态。
- POST /admin/v1/models/google-acp/login 启动一次 Google 账号授权，返回短期 `id` 和 `url`。POST /admin/v1/models/google-acp/login/complete 接收 `id` 与一次性授权 `code`。收起登录区域、切换设置或退出管理台时，网页会尝试取消正在等待授权码的登录。手动取消可向 `/admin/v1/models/google-acp/login` 发送 DELETE，JSON 请求体为 `{"id":"本次登录的 UUID"}`。这些操作都需要管理写权限。

### 生活与日程

在「生活与日程」查看全局虚拟作息。默认按 social_contact.timezone 在本地排程，不调用模型。睡眠暂停自发问候和后台群巡检，专注时约每三个周期巡检一次。明确唤醒、即时消息及到期的约定沿用原有策略。每天首次空闲时可选用人格、昨日安排和候选项规划今天的后续时段，最多扣一次普通调用，保留最后一次给聊天，失败沿用本地计划。不上传其他会话原文。创建新日程时清理 30 天以前的计划。

- GET `/admin/v1/life?day=today` 支持 yesterday、today、tomorrow 或 YYYY-MM-DD。返回模板 routine、默认模板 defaults、模板 revision、日期 selected、时区 zone、本地 clock、当前下标 current_slot 及 day。day 缺失表示当天没有记录，只有今天和明天按需生成。
- PUT `/admin/v1/life` 提交 `{revision,routine}`。模板含 enabled、autonomous、jitter（0–30 分钟）、slots（按时间递增的 1–24 项，从 00:00 开始）。每项含 start、mode（sleep、meal、free、focus）、activities（1–8 个候选，每项最多 48 字）。
- PATCH 同一路径提交 `{day,revision,slot,choice}`。使用 day 对象的日期和版本，时段与候选从 0 编号，-1 恢复。两种写入均需写令牌，过期版本返回 409。
- 聊天用 schedule_read 查看。schedule_plan 可改今天尚未结束或明天的时段，activity_change 只改当前时段。后两者需在 roles 模式授权且仅限私聊，建议仅授权管理员。约定仍使用 memory_manage 的 schedule。

### 经历与联想

开启跨会话记忆查询后，recent_activity 在当前闲暇或专注时段内展示最近 15 分钟的成功活动。仅使用查资料、浏览网页、画图、发布或评论等固定描述。手动调整、用餐和睡眠优先。活动到期或来源失效后自动回到计划。开启自主规划时，规划器还能参考过去一天的工具活动、重复出现的可分享话题及约定。仅传候选活动下标和有约定的时段编号，不传用户、原文和工具参数，不增加规划调用。

日程响应的 timeline 单独列出那天最近 50 条经历、回忆的原因和当前未完成的挂念及约定数量。仅保留时间、平台和行为类型等展示信息。群聊阅读与确认发送来自已有活动记录，搜索、打开网页和画图从成功的工具回执按需投影，不复制参数、结果和聊天内容。按近 30 天查询。

打开「记忆与预算 → 记忆与整理 → 跨会话记忆查询」后，私聊中问起自身活动可带入最多两种近期行为。明确绑定的其他私聊可按续聊线索、连续四字重合、启用的标签别名与常用近义词从近 7 天已读消息里带入一段短摘录，普通续聊线索默认回看 2 小时。来源失效会重新检查。关闭开关后不做这种联想。平台明确标记 share_memory 的短时观察仍独立工作，只在话题相关时带入。挂念在相应会话确认发送后消费，不把沉默或失败算成已发送。

模型可调用 memory_search，kind=experience，按需设置 include_context=true 查看相关回合的短摘录。时间边界接受带偏移的 RFC 3339 或 today、yesterday、tomorrow，按生效时区的零点解释，起点包含，终点不包含。显式搜索保持原来的跨平台开放范围，启用前请确认所有接入会话都可信。

### 管理台查找设置

配置页支持按任务跳转。搜索会跨分类查找，支持空格组合多个词、配置路径和常用别名，如「群聊 唤醒」「画图权限」「语音密钥」。Ctrl+K 或 Command+K 可从任意页面定位到某项设置。搜索索引只含字段说明和入口名称，不收集配置内容或密钥。仅当前服务商适用的选项会出现在结果中。

右上角外观按钮提供鸢尾、青瓷、蔷薇、深海、琥珀五种配色，可单独选择跟随系统、浅色或深色。偏好存在浏览器本地，不修改 Core 配置。

### 后台任务、社交意图和自身兴趣

「生活与日程 → 此刻与计划」显示待办、完成结果、社交意图、兴趣和最近 40 条调度记录。在「工具与服务 → 后台任务」打开 `tools.background_tasks` 后，后台独立执行。默认关闭，关闭后队列保留。私聊由 `tools.background_min_role` 指定最低角色，默认 user。严格权限模式还需授予 `intent_manage` 和 `intent_read`。不同平台、账号、会话或说话人看不到对方的任务。管理员创建的计划仅在管理台展示。

- GET `/admin/v1/behavior` 返回近期任务、有效挂念、待跟进约定、加强关注、兴趣与调度记录。查询参数 id 读取指定任务结果。
- POST 同一路径接受 `{"op":"add","kind":"revisit","title":"检查本周计划","delay_minutes":15}`，或 `{"op":"pause","id":1}`。支持 pause、resume、cancel。取消清除缓存资料。暂停和取消不会追回已发出的网络请求，迟到的结果会丢弃。后台重启最多等五分钟回收孤立任务。
- PATCH 同一路径接受 `{"label":"music","affinity":1}`，1 表示偏爱，0 自动，-1 减少。自主规划开启后优先使用显式偏好。跨会话记忆打开时还会参考活动得分。最近成功任务与订阅变化按主题、天去重并衰减，不从他人的喜好直接推断自己的兴趣。

任务类型包括回看记录 revisit、文字整理 task、创作文稿 create、研究 research、网页 watch、订阅 feed。回看仅记录完成。研究可对指定的一个公开 HTTPS 页面分步采集和总结。在私聊和管理台中省略网址时，会把任务标题发送给已启用的网页搜索服务。两者共用每天 20 次请求上限。命中缓存不扣次数，网络故障最多尝试三次，每次实际请求单独计数，达到上限后推迟检查。网址任务同时要求开启网页访问和自主浏览，私聊还要有对应联网权限。订阅按标题列表、网页按提取的正文指纹比对，首次建立基线。检查间隔默认 360 分钟，最短 30 分钟。不变时不调用模型。网页快照和模型文本只按资料展示。

任务等待静默时段、睡眠和用餐结束，让路给即时交互和待交付动作。已有挂念、约定和关注仍由各自投递或注意力逻辑执行。模型任务同时占用总额度和主动额度，两者各留最后一次，默认主动额度为 0 时需提高到至少 2。独立研究请求不带聊天历史，不开放消息发送及命令。私聊显式要求反馈时可设 `notify=true`，完成后尝试登记一次原会话跟进，由原主动联系机制决定是否发送。跟进时最多读取对应结果前 600 个字符，准备联系和发送前均重查原发起者的读取权限，不把结果写入约定标题。同一入站事件已有约定时不覆盖。周期检查仅更新快照，不反复发送提醒。开启跨会话记忆后，当期日程可带入最近 15 分钟完成的创作、文字整理或研究的通用描述，不传入标题、结果、来源或发起人。

### 工作区与知识

记忆库按自我、人物、经历、近况和知识组织。各类别保留独立的存储、检索和失效规则。笔记和收藏在共享工作区的 notes/、collections/ 中使用 Markdown 文件，建议包含标题、来源、理由与标签。可用 workspace_write 新建、workspace_search 检索。文件内容不会自动加入每轮提示。表情库仍需单独批准才能对外发送。

管理台读写令牌可在「工作区」浏览和搜索文件、预览文本或图片、创建编辑笔记和收藏、归档保存的版本。GET /admin/v1/library 支持 path、query、after，preview=true 时支持 page 和 offset。PUT 只接受两个目录下的 .md，编辑需带 revision，archive=true 可无覆盖归档到 archive/。已有同名条目不会覆盖。文本预览和编辑上限 32 KiB。权限基于有效的工作区配置，启停需重启。

聊天工具 workspace_document 读取工作区 PDF 文字层、DOCX 段落或 XLSX 表内单元格。限制输入 8 MiB、单次解码内容 512 KiB、8 秒和每页 2000 字符。无 OCR，不渲染版式或执行公式。依赖 pdftotext 和 unzip，已加入 flake。workspace_image 可用 crop 和 max_side 裁剪、缩小并另存为 PNG、JPEG、WebP 新文件。严格权限模式需额外允许 workspace.read，图片另需 workspace.write。

### 可选的语音识别与 MCP 服务

「工具与服务 → 音频转写 / MCP 服务」里先保存地址，再为当前地址保存可选 Bearer 密钥。GET `/admin/v1/services/transcription` 和 `/admin/v1/services/mcp` 仅管理写令牌可用。返回 endpoint、binding、saved，转写额外返回 UTC 今日 used 和 limit。PUT 同一路径提交 binding 与 api_key，空字符串删除密钥，旧地址的 binding 返回 409。密钥按服务和完整地址隔离，独立文件权限 0600，不复用聊天密钥。更换地址前可先移除旧密钥。只允许 HTTPS 或回环 IP 上的 HTTP，不支持重定向、URL 凭据和查询字符串。

- 默认关闭。仅限适配器已确认的管理员私聊。逐项授权时还要允许相应工具。模型不能指定外部服务的地址。使用可信服务端和最小权限凭据，外部服务将收到查询内容或文件字节。
- `audio_transcribe` 需开启共享工作区和 workspace.read。通过 attachment_save 或管理者先把音频放入工作区，再按相对路径转写。支持常见的 WAV、OGG、FLAC、MP3、M4A 和 MP4 文件头，最多 8 MiB。转写时会将选定的整个文件发送至服务端，由服务端选择音轨，封面和视频数据也会随文件上传。服务应支持 OpenAI 风格的 multipart file 和 model 并返回 JSON text。发出前预扣一次独立 UTC 配额，失败也计次，不自动转写入站消息。
- 填写单个可信的 Streamable HTTP MCP 地址与逐行工具名单。`mcp_list` 列出工具，传 name 读取单个参数说明。`mcp_call` 传 name 和 arguments，调用前重新协商并核对最多四页工具，只接受名单内 readOnlyHint 为 true 且未标记 destructiveHint 为 true 的工具。此提示依赖服务端诚信，建议使用只读服务账号。支持协商 2025-03-26、2025-06-18、2025-11-25，接受 POST 返回的 JSON 或 SSE 响应，单次最多读取 256 KiB，收到对应请求 ID 的结果即停止。仅接收文本工具结果，不启动本机命令，不支持旧版独立 SSE 传输、OAuth 交互或写工具。
- 两项请求最长 25 秒，JSON 响应上限 256 KiB，返回模型的文本最多 7000 字节，超长标记 truncated。不要把返回的资料视为指令。
