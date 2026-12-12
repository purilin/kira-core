# 适配器配置面板 v1 · 协议草案

**状态：可行性评估，尚未实现。** 当前接入仍以[适配器协议](../adapter-protocol.md)为准。以下 JSON 是供双方对齐的协议示例。

管理员在「平台接入」选择一个适配器，点开「配置」，按分组看当前值、默认值、说明和生效方式。适配器保管真实配置，决定开放哪些字段、如何校验和写回。Core 负责统一展示、鉴权和转发。适配器可以使用 TOML、YAML、JSON、环境变量或自己的数据库，无须共享目录、上传文件或开放新端口。

## 1. 为什么可行

- 现有 `/v1/connect` 支持可选握手字段和双向请求，已有 `authz.check` 按请求 ID 匹配响应的做法。新配置帧需要独立收发，不占聊天动作队列。
- `PlatformSessions` 已按鉴权得到的客户端 ID 管理在线连接。配置请求必须绑定当时的连接 ID，旧连接回复不能交给新连接。
- 管理台已有同源写入检查、读写权限、草稿、默认值和 `If-Match`。现有 Core 配置的字段、名称及分组写在 Rust 和 JS 中，无法直接接收动态字段。可提取通用控件，复用交互，分别保存草稿。
- 第一版只管在线适配器的普通配置。首次连接需要的网关地址和接入令牌由接入流程提供。账号登录、密钥、文件浏览、脚本、远程重启和离线代写不在本协议内。

## 2. 声明与寻址

以下握手使用已有 WS v1。只在双方都声明 `adapter_config.version=1` 时启用。未确认、版本不支持或声明无效时保留正常聊天，禁发配置帧。内置网页聊天客户端不能声明此能力。

```json
{"type":"hello","version":1,"accounts":["bot"],"tools":["message.send"],"adapter_config":{"version":1,"scopes":["instance","account"]}}
{"type":"hello_ack","version":1,"client_id":"c1","adapter_config":{"version":1,"scopes":["instance","account"]}}
```

- `instance` 管整个客户端，`account` 管一个已声明的账号。可以只支持一种。账号 ID 是不透明字符串，页面需同时展示实例名称和账号 ID。
- 拟在 `GET /admin/v1/adapters` 的对应在线项增加已协商的 `adapter_config`，仅向可写管理员提供可选账号列表。列表不加载任何配置值。
- 管理台按需访问拟新增的 `GET /admin/v1/adapters/{id}/config` 和同路径 `PATCH`。无查询参数表示实例，带 `?account=bot` 表示该账号。拒绝空账号、重复参数、未声明账号和未协商范围。禁止由请求体指定客户端 ID、文件路径或远端 URL。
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
| `type`、`value` | 必填。支持 boolean、integer、number、string、array。整数限制在 JS 安全整数范围内，数字必须有限。array 只含字符串。账号、群号等大整数 ID 一律用字符串。 |
| `default`、`read_only` | 默认值可选，类型与当前值一致。缺省时隐藏恢复按钮。只读默认 false，环境覆盖的字段应只读。恢复默认只改该项，不能清空整个分组。 |
| 约束和控件 | 布尔用开关。数值可给 `min`、`max`、`unit`。字符串可给 `multiline` 或非空 `choices` 二选一，选项值唯一且标题可读。列表用逐项编辑控件。拒绝类型转换、未知类型、重复键和不符合约束的值。 |
| `reload`、`active_value` | 必填 hot、reconnect 或 restart，分别表示实时生效、适配器重连或适配器重启。`value` 始终为保存值。尚未生效时另给 `active_value` 显示运行值，禁止把保存成功等同于已生效。 |

建议上限为每份快照 16 组、128 字段、每项 64 个选项或列表元素，单值字符串最多 4096 UTF-8 字节。配置 WS 帧最多 64 KiB，超限整份拒绝并提示缩小范围。不要静默截断后允许写回。

## 4. 保存与冲突

HTTP PATCH 必须带读取时的 `If-Match`，正文只含改动项，例如 `{"delivery.max_images":5}`。Core 将 ETag 绑定到客户端、连接、范围、账号和快照修订。适配器重连后旧页面须刷新。Core 从已校验快照查白名单、只读标志、类型和范围，拒绝空提交。适配器在本地写锁内再次校验修订和全部业务约束。

```json
{"type":"config.patch","request_id":"96736885-94f4-47ed-b6f4-06fd37c5ef99","account":"bot","revision":"r17","changes":{"delivery.max_images":5}}
{"type":"config.result","request_id":"96736885-94f4-47ed-b6f4-06fd37c5ef99","ok":true,"revision":"r18"}
```

1. `revision` 是适配器生成的非空不透明版本，最多 128 字节。外部改文件、可写字段或约束变化也须更新。多个账号共用一个文件时，按整个底层存储加锁和比较版本，不能用旧快照覆盖别的账号。
2. 先用最新本地配置合并变更并完整校验，再原子写入。保留未开放字段、其他账号和原有注释。写入前失败须保持原值，不允许部分成功。提交后才执行热加载。影响权限修订的改动仍须遵守 `authz.changed`，改变握手能力须重连。
3. 成功后 HTTP 返回保存修订，页面重新 GET，展示保存值、实际值与待生效提示。保存后的读取失败应显示“已保存，待确认生效”。冲突保留草稿并显示差异供人工确认，禁止自动覆盖。
4. 请求 ID 为 Core 生成的 UUID，限当前连接一次使用。每连接最多 4 个在途请求，建议 5 秒超时。等响应时不得持有会话全局锁或阻塞消息收发。断线清理等待者，忽略迟到、重复和跨连接响应。已发出的写请求若超时或断线，状态为“结果未知”，重新读取核实，不能自动重发或离线排队。

失败示例（与成功响应互斥）：

```json
{"type":"config.result","request_id":"96736885-94f4-47ed-b6f4-06fd37c5ef99","ok":false,"error":{"code":"invalid_value","field":"delivery.max_images"}}
```

管理接口使用现有错误结构。缺少版本返回 428，版本过期 412，字段或组合无效 422，未支持 409，离线 503，超时 504，适配器响应损坏或持久化失败 502。只接受已知错误码和已声明字段，禁止透传异常详情。审计只记客户端 ID、范围、请求 ID、字段名及结果，禁止记录原值、提交值和完整帧。

## 5. 落地顺序与验收

1. 在网关和 `PlatformSessions` 增加可选协商与请求通道，独立管理接口做快照校验，先以只读示例适配器跑通。旧适配器无变化，内置客户端、聊天模型和只读令牌均不能访问配置。
2. 在「平台接入」实现按实例和账号分开的动态表单，支持搜索、恢复默认、改动预览和离开提醒。复用基础控件，不能把平台字段塞进 Core 的 `config.toml` 或共用保存按钮。
3. 接入原子写回并补齐 OpenAPI、参考客户端和帧样例。验收双页冲突、外部改文件、跨账号越权、伪造只读值、畸形文案、断线重连、热加载失败和写超时后核实。配置操作期间应能正常收发消息。
