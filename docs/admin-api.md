# Core 管理接口 v1

`[admin].listen` 配置独立的 loopback 监听，例如 `127.0.0.1:4711`。省略时关闭。
启动时设置 `CHATD_ADMIN_READ_TOKEN`，可另设不同的 `CHATD_ADMIN_WRITE_TOKEN`。
两种令牌均至少 32 个可见 ASCII 字符。通过 `Authorization: Bearer <token>`
传递，写令牌可查询与修改，读令牌只可查询。专用监听与适配器端口分别认证。
浏览器写请求采用同源策略，响应禁止缓存。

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

记忆列表只返回来源、受众、时间和版本。遗忘、任务重试及身份绑定记录元数据审计。
用相同 person_id 为已验证的私聊身份建立可撤销关联。绑定只影响 Core 记忆读写语义。
接口字段及状态码见 [OpenAPI](admin-openapi.json)。

`GET /admin/v1/events?after=ID` 提供带游标的 SSE。客户端也可用 `Last-Event-ID` 续读。
管理护栏要求在 fetch 流上附 Bearer 凭据。历史窗口有界，游标超出时收到 `reset`，
随后可重新读取快照。浏览器同时打开过多流会返回 503。
