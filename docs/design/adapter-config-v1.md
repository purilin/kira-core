# 适配器配置面板 v1

**已实现，可选扩展。** 连接方式见[适配器协议](../adapter-protocol.md)。可直接参考 [Python 客户端](../../examples/adapter/kira_client.py) 和[配置示例](../../examples/adapter/config_demo.py)。

管理员在「平台接入」选择一个适配器，点开「配置」，按分组看当前值、默认值、说明和生效方式。适配器保管真实配置，决定开放哪些字段、如何校验和写回。Core 负责统一展示、鉴权和转发。适配器可以使用 TOML、YAML、JSON、环境变量或自己的数据库，无须共享目录、上传文件或开放新端口。

## 1. 接入清单

1. 在管理台「平台接入」创建外部身份。使用现有 `/v1/connect` 连接，额外声明 `adapter_config`。旧适配器不受影响。
2. 收到 `config.get` 时按范围给出字段说明、有效约束、保存值与修订。不要把真实机密放入值、默认值、描述、异常或日志。
3. 收到 `config.patch` 时重新校验、保存并返回结果。保持接收循环畅通，每次用原 `request_id` 关联响应。
4. 在网页点「配置」，检查实例及账号隔离、改动预览、重载提示、文件冲突和离线行为。Core 不启动或重启适配器，不托管文件或账号登录，不排队离线修改。

## 2. 声明与寻址

以下握手使用已有 WS v1。只在双方都声明 `adapter_config.version=1` 时启用。未确认、版本不支持或声明无效时保留正常聊天，禁发配置帧。内置网页聊天客户端不能声明此能力。

```json
{"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"],"adapter_config":{"version":1,"scopes":["instance","account"]}}
{"type":"hello_ack","version":1,"client_id":"c1","adapter_config":{"version":1,"scopes":["instance","account"]}}
```

- `instance` 管整个客户端，`account` 管一个已声明的账号。可以只支持一种。账号 ID 是不透明字符串，页面需同时展示实例名称和账号 ID。
- `GET /admin/v1/adapters` 和 `GET /admin/v1/clients` 的在线项可包含已协商的 `adapter_config`，仅向可写管理员提供 `adapter_config.accounts` 账号列表。列表不加载任何配置值。
- 管理台按需访问 `GET /admin/v1/adapters/{id}/config` 和同路径 `PATCH`。无查询参数表示实例，带 `?account=bot` 表示该账号。拒绝空账号、重复参数、未声明账号和未协商范围。禁止由请求体指定客户端 ID、文件路径或远端 URL。
- 两个接口都要求管理台写权限，GET 需显式检查 `can_write`。平台用户角色与此权限无关。永不注册为 AI 工具，不接收聊天触发，不进入提示词、事件库、记忆或模型预算。

## 3. 读取并渲染

Core 发送 `config.get`。实例请求省略 `account`。适配器返回一个自含的快照，字段与分组按数组顺序展示。HTTP GET 返回其中的 `snapshot`，并设置强 ETag。

```json
{"type":"config.get","request_id":"806608cd-0b9a-4937-823c-812646e524be","account":"bot"}
```

```json
{
  "type":"config.result",
  "request_id":"806608cd-0b9a-4937-823c-812646e524be",
  "ok":true,
  "snapshot":{
    "revision":"r17",
    "groups":[
      {"id":"delivery","title":"消息投递","description":"只影响这个账号向 Core 上报的消息。","fields":[
        {"path":"delivery.images","title":"接收图片","description":"关闭后只上报图片摘要。","type":"boolean","value":true,"default":true,"reload":"hot"},
        {"path":"delivery.max_images","title":"单条消息图片上限","description":"超出部分只保留摘要。","type":"integer","min":1,"max":8,"unit":"张","value":3,"default":4,"reload":"hot"},
        {"path":"delivery.mode","title":"消息节奏","description":"即时适合按键等实时交互。","type":"string","choices":[{"value":"conversational","label":"自然对话"},{"value":"immediate","label":"即时响应"}],"value":"conversational","default":"conversational","reload":"reconnect"}
      ]},
      {"id":"network","title":"网络","fields":[
        {"path":"network.timeout","title":"连接超时","description":"由部署环境指定，请在宿主机修改。","type":"integer","unit":"秒","value":10,"read_only":true,"reload":"restart"}
      ]}
    ]
  }
}
```

### 字段约定

| 属性 | 规范 |
| --- | --- |
| `id`、`path` | 分组 ID 与字段路径各自全局唯一。每段匹配 `[a-z][a-z0-9_]*`，路径以点分段，最多 128 字节。禁用 `constructor`、`prototype`。作为不透明键存入 Map，禁止按路径写入任意 JS 对象或文件。 |
| `title`、`description` | 分组和字段必填本地化短标题，最多 64 字。可选说明最多 256 字，说明改动后果、依赖或只读原因。所有文案按纯文本显示，禁止 HTML、JS、远程组件及可执行表达式。 |
| `type`、`value` | 除 secret 不得有 value 外均必填。支持 boolean、integer、number、string、array、table、secret。整数限制在 JS 安全整数范围内，数字必须有限。array 只含字符串。账号、群号等大整数 ID 一律用字符串。 |
| `default`、`read_only` | 默认值可选，类型与当前值一致。缺省时隐藏恢复按钮。只读默认 false，环境覆盖的字段应只读。恢复默认只改该项，不能清空整个分组。 |
| 约束和控件 | 布尔用开关。数值可给 `min`、`max`、`unit`。字符串可给 `multiline` 或非空 `choices` 二选一，选项值唯一且标题可读。列表用逐项编辑控件。拒绝类型转换、未知类型、重复键和不符合约束的值。 |
| `reload`、`active_value` | 必填 hot、reconnect 或 restart，分别表示实时生效、适配器重连或适配器重启。`value` 始终为保存值。尚未生效时另给 `active_value` 显示运行值，禁止把保存成功等同于已生效。 |

上限为每份快照 16 组、128 字段、每项 64 个选项或列表元素，单值字符串最多 4096 UTF-8 字节。配置 WS 帧最多 64 KiB，超限整份拒绝并提示缩小范围。不要静默截断后允许写回。

### 条件、表格和密钥

以下为字段数组片段。指向的 `delivery.images` 来自上面的快照。

```json
[
  {"path":"delivery.caption","title":"自动生成图片说明","type":"boolean","value":false,"reload":"hot","show_if":{"path":"delivery.images","equals":true}},
  {"path":"rooms","title":"允许的会话","type":"array","value":["room-1"],"default":[],"reload":"hot"},
  {"path":"roles","title":"成员权限","type":"table","value":[{"actor":"01","role":"user"}],"reload":"hot","columns":[
    {"key":"actor","title":"用户 ID","type":"string"},
    {"key":"role","title":"角色","type":"string","choices":[{"value":"user","label":"用户"},{"value":"admin","label":"管理员"}]}
  ]},
  {"path":"service.key","title":"服务密钥","type":"secret","configured":true,"reload":"restart"}
]
```

- `show_if` 只允许引用同一快照中无条件的 boolean、integer 或 string 字段。以合并本次修改后的值做等值比较，隐藏项不可提交，不执行表达式。隐藏字段不会自动删除其已保存值。
- `table` 按整张表保存，最多 64 行和 8 列。列包含唯一的 `key`（单段标识符，最多 64 字节）、标题和类型，支持 boolean、integer、number、string 及其数值范围和枚举。每行必须正好包含所有列。适配器自行检查唯一性、角色等业务约束。
- `secret` 只允许返回 `configured` 布尔状态，严禁返回 `value`、`default` 或 `active_value`。网页只允许单独替换一个非空密钥，留空表示不修改。此时新值会经 Core 转发给对应适配器。只在受信的本机连接或加密链路使用，不能用该机制分发 Core 管理令牌或网关接入令牌。Core 无法判断普通字符串中是否含有凭据，适配器必须主动排除。
- 仅使用本文定义的字段属性。未知类型、非法路径、重复字段、超限快照会被整体拒绝，以免管理台误写。

## 4. 保存与冲突

HTTP PATCH 必须带读取时的 `If-Match`，正文只含改动项，例如 `{"delivery.max_images":5}`。Core 将 ETag 绑定到客户端、连接、范围、账号和快照修订。适配器重连后旧页面须刷新。Core 在写入前再取一次快照，检查 ETag 及最新字段白名单、只读标志、类型和范围，拒绝空提交。适配器在本地写锁内再次校验修订和全部业务约束。

```json
{"type":"config.patch","request_id":"96736885-94f4-47ed-b6f4-06fd37c5ef99","account":"bot","revision":"r17","changes":{"delivery.max_images":5}}
{"type":"config.result","request_id":"96736885-94f4-47ed-b6f4-06fd37c5ef99","ok":true,"revision":"r18"}
```

1. `revision` 是适配器生成的非空不透明版本，最多 128 字节。外部改文件、可写字段或约束变化也须更新。多个账号共用一个文件时，按整个底层存储加锁和比较版本，不能用旧快照覆盖别的账号。
2. 先用最新本地配置合并变更并完整校验，再原子写入。保留未开放字段、其他账号和原有注释。写入前失败须保持原值，不允许部分成功。提交后才执行热加载。影响权限修订的改动仍须遵守 `authz.changed`，改变握手能力须重连。
3. 成功后 HTTP 返回保存修订，页面重新 GET，展示保存值、实际值与待生效提示。保存后的读取失败应显示“已保存，待确认生效”。冲突保留草稿并显示差异供人工确认，禁止自动覆盖。
4. 请求 ID 为 Core 生成的 UUID，限当前连接一次使用。每连接最多 4 个在途请求，每个 WS 请求 5 秒超时。等响应时不得持有会话全局锁或阻塞消息收发。断线清理等待者，忽略迟到、重复和跨连接响应。已发出的写请求若超时或断线，状态为“结果未知”，重新读取核实，不能自动重发或离线排队。

失败示例（与成功响应互斥）：

```json
{"type":"config.result","request_id":"96736885-94f4-47ed-b6f4-06fd37c5ef99","ok":false,"error":{"code":"invalid_value","field":"delivery.max_images"}}
```

管理接口使用现有错误结构。缺少版本返回 428，版本过期 412，字段或组合无效 422，未支持 409，离线 503，超时 504，适配器响应损坏或持久化失败 502。只接受已知错误码和已声明字段，禁止透传异常详情。Core 的写入审计只记录客户端 ID 和是否收到成功结果，禁止记录原值、提交值和完整帧。

适配器可返回 `stale_config`、`invalid_field`、`invalid_value`、`read_only`、`unsupported` 或 `storage_error`。写入是否完成无法确定时使用 `unknown`。Core 将不确定的写入映射为 `adapter_save_unknown`，禁止自动重试。

## 5. Python 最小联调

在仓库根目录使用 Python 3.10+，安装 `aiohttp`。为示例单独创建适配器令牌，通过环境变量 `KIRA_ADAPTER_TOKEN` 提供。可用 `KIRA_BASE_URL` 覆盖默认的 `http://127.0.0.1:4710`。

```sh
python3 examples/adapter/config_demo.py ./demo-settings.json
```

示例只提供配置面板，不发送聊天消息。它按实例和两个测试账号分别保存设置，第一次保存时创建 JSON 文件，保留未开放的键。示例按单个进程管理该文件，生产环境多个写入方应共同使用文件锁或数据库事务。

接入自己的平台时，传入 `KiraClient(..., adapter_config=handler)`。处理器提供 `scopes`、异步 `read(account)` 和异步 `patch(account, revision, changes)`。实例级的 account 为 None。前者返回 snapshot 对象，后者返回新 revision 字符串。业务校验失败抛出 `ConfigRejected("invalid_value", "字段路径")`。客户端处理协商、请求 ID 和回执，适配器负责落盘及实际应用。
