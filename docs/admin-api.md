# Core 管理接口 v1

`[admin].listen` 配置独立的 loopback 监听，例如 `127.0.0.1:4711`。省略时关闭。
启动时设置 `CHATD_ADMIN_TOKEN`，用这一个令牌登录网页即可查看和编辑。已有的 `CHATD_ADMIN_READ_TOKEN`、`CHATD_ADMIN_WRITE_TOKEN` 仍可使用，便于旧部署升级。
令牌至少包含 32 个可见 ASCII 字符，通过 `Authorization: Bearer <token>` 传递。专用监听与适配器端口分别认证。
浏览器写请求采用同源策略，响应禁止缓存。

## 浏览器管理台

启用管理监听后，访问 http://127.0.0.1:4711/admin/。页面由 chatd 随二进制提供，无独立前端服务。首次打开时输入管理令牌。勾选「在此浏览器保持登录」后，浏览器会按站点保存令牌并在重新打开时校验。断开连接会移除已保存的令牌。关闭此选项可只在当前页面使用令牌。

配置页支持分组、搜索、筛选配置文件中明确设置的字段，以及逐项恢复默认值。修改先进入草稿，点击保存后才写入 TOML。应用状态区展示磁盘修订、生效修订、等待加载或等待重启。发生版本冲突时，可以加载磁盘内容并保留草稿，然后重新确认保存。配置项在编辑或等待加载时显示当前生效值，默认值可以展开查看。核心人格可以查看原文、直接编辑或恢复默认。Google ACP 的 Gemini API Key 和 OpenAI 兼容绘图密钥可分别在网页保存，管理台只显示认证来源。

「工具与权限」展示 `GET /admin/v1/config` 中的 `tool_status`，包括工作区生效状态、搜索密钥是否设置、虚拟终端的只读命令名和整理命令名和内部授权模式。接口不会返回搜索密钥。可编辑字段见[本地工具](local-tools.md)。会话并行数在「回复与注意力」设置。配置 schema 的 `reload` 区分热加载和重启生效。

图像生成页配置独立供应商、开关、每日额度和最低角色。`GET /admin/v1/config` 的 `image_generation_usage` 返回 UTC 日期、已占用次数和工作区开关状态。通过 `GET /admin/v1/images/credentials` 查看图像 API Key 的来源，写令牌可用 `PUT` 保存 `{"api_key":"…"}`，或用 `DELETE` 移除已存密钥。详见 [图像生成](image-generation.md)。

回合调试页按平台或会话筛选，可输入入站事件 ID 查看仍在等待的事件或跳到已经生成的回合。回合详情提供工具调用、动作回执状态和 token 用量，可展开或复制元数据 JSON。运行概览展示待处理事件、出站队列、模型额度与在线适配器。聊天曲线支持 24 小时、7 天和 30 天，按平台、账号和会话筛选。选择时段后可以跳转到对应的回合列表。运行日志支持按级别、模块、事件关键词、时间和关联会话筛选。

记忆库按原始记录、近期上下文、长期记忆、人物与关系、主动联系和核心设定组织，支持按平台、会话、发言人和关键词筛选，并可追溯到源事件。用写令牌编辑情景摘要、主题、重要程度或事实内容，保存时核对修订。聊天原文和成功发送的回复保留为只读记录。记忆正文通过独立的管理接口读取，原有元数据接口提供排障所需的状态。

关系图谱按平台与会话区分图中的节点。可以拖动与缩放画布、点选节点聚焦邻接关系，也可用列表选择。写令牌可以从私聊情景添加关系、修改关系对象和描述，以及停用关系。原始情景、事件和编辑审计继续保留。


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
- POST /admin/v1/models/google-acp/login 启动一次 Google 账号授权，返回短期 `id` 和 `url`。POST /admin/v1/models/google-acp/login/complete 接收 `id` 与一次性授权 `code`。两者都需要管理写权限。
