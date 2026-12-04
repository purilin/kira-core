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

通过管理配置或 TOML 修改 [memory].cross_conversation_search 可控制显式的全局记忆搜索。默认关闭，启用后模型可以查询 Core 保存的所有平台、账号和会话。该开关会向所有会话开放这项查询。
