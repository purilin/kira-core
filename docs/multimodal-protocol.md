# Kira 多模态接入设计

启用图片输入后，Kira 可将用户发来的 PNG、JPEG 或 WebP 交给现有的多模态主模型。用户在两张图之间补一句话，或明确引用刚发过的图，模型可以辨别哪张图来自哪条消息，并像处理文字一样决定回复、调用工具、等待或沉默。适配器继续是独立的 WS 客户端。

图片通过 Rig 的 `UserContent::Image` 随正文进入同一次 Chat Completions 请求。首版使用一个主模型。图片选择由 Core 在本地完成，工具搜索产生的模型续步仍按每次实际请求计费。

## 看图模式

`[model].image_read_mode` 默认为 `"on_demand"`。模型先收到同一会话内稳定的附件标识。需要翻找旧附件时可用 `history_search`，需要理解画面时调用 `image_open`。Core 在已有预算的续步中取图，把原生图像随请求发送。成功取到的图可在 Core 进程的独立内存缓存中复用，缓存最多 64 MiB，单项有效期 24 小时。撤回或替换后无法再打开旧图。进程重启后可通过适配器重新取图。

`"inline"` 模式沿用下文的本轮和引用取图策略。两种模式使用相同的 WS 协议。

## 1. 适配器报告收到的内容

客户端通过现有 `/v1/connect` 发事件。认证、平台账号和收件回执沿用现有协议。正文可以带有序的 `content.parts`。

```json
{
  "type": "event",
  "account": "bot",
  "conversation": "team",
  "external_event_id": "42",
  "kind": "message",
  "actor": "alice",
  "hint": "interactive",
  "delivery": "conversational",
  "content": {
    "text": "这两张截图哪里不同？",
    "parts": [
      {"type": "image", "media_ref": "m_42_0", "mime": "image/png"},
      {"type": "text", "text": "这两张截图哪里不同？"},
      {"type": "image", "media_ref": "m_42_2", "mime": "image/jpeg", "size_bytes": 195420}
    ]
  }
}
```

- 支持 `text` 和 `image` 段，每条消息最多处理前 32 段。图片的 `media_ref` 是适配器生成的不透明 ID，最多 256 字节，实际平台地址和凭据由适配器保留。`size_bytes` 可省略，且只用于预筛选。
- 有至少一段可用的非空文本时，文字取自 `parts`。只有图片、段缺失或段解析失败时，可以用 `content.text` 补齐文字一次。适配器应继续发这份回退文本，旧版 Core 仍能读。单个无效或未知段保留位置和不可用状态，其余段照常处理。
- Core 先保存事件原文再发 `receipt`，相同客户端、账号和外部事件 ID 的重投使用首次保存的事件。定位图片使用所属客户端、账号、会话、外部事件 ID 和段序号，并核对该位置的 `media_ref`。Core 以首次提交的数据为准，平台不能用别的会话引用借到图片。
- 适配器在 `hello` 附 `"media":{"fetch":true}` 表示能按请求提供字节。支持时 `hello_ack` 回 `"media":{"version":1,"max_chunk_bytes":262144,"max_image_bytes":8388608}`。双方都声明后才可发送媒体帧；旧客户端按原协议通信。

## 2. inline 模式何时取图

```text
WS 收事件 → SQLite 落盘并回执 → 注意力选出批次 → 预留现有模型调用额度
    → Core 选图 → kira-gateway 向原适配器取图 → kira-ai 发送图文和本步可见工具
```

1. 唤醒、焦点、关注和静默窗口沿用当前规则。未被选入回合的收件不会触发下载、图片解析或模型调用。预算不足或配置只接收文本时，不请求图片。
2. 候选来自当前批次，以及批次中 `kind=message` 的消息用 `relates_to` 明确引用的一层来源事件。引用必须匹配当前客户端、账号和会话。先选有效引用图，再选批次中的图，重复的事件段只算一次。各组优先最新的来源事件，同一消息按段序号挑选。最多自动取两张，其余标为 `not_selected`；提交给模型时按事件序号、段序号排列，并保留文字与图的位置。
3. 选定图片并行取，用同一个最长 3 秒的等待窗口。首版默认单图 8 MiB、整轮图片合计最多 16 MiB，每张最多 1600 万像素。头部和解码尺寸检查在受限资源内完成。时间窗口覆盖全部图片，未完成的段进入占位路径。
4. Core 在取图前和调用模型前检查图源。撤回与编辑按原来源事件的序号判断，覆盖「旧图先被撤回，之后才被引用」的场景。编辑携带可读的新图片时，由之后选中的消息版本处理。本轮实际使用的引用图源与模型步骤和动作在同一事务登记为依赖，依赖不计入已读事件。领取写动作的事务同时检查依赖，编辑、撤回或明确取消会拦截尚未派发的写动作。下一模型步前发现来源失效会结束续步。已在途的模型请求或平台动作可能已经被对端处理。
5. 同一回合的工具续步复用内存中的图片，仍随每个实际请求发送给供应商并按其规则计费。Core 持久化选中的图源和回合依赖。重启后先核对来源，已有来源被撤回或编辑就结束续步。仍有效的来源在下一步的原有额度下重新取图，下载失败则使用占位。已有动作以持久化的状态和回执为准。

## 3. WS 取图协议

Core 向拥有该事件且当前认证的连接发送请求，绑定连接代次。同一个 `request_id` 仅可用于一次传输。

```json
{"type":"media.request","request_id":"c56232df-e01a-4cf3-bfd3-e1a2ad46e4e4","account":"bot","conversation":"team","external_event_id":"42","part_index":0,"media_ref":"m_42_0","mime":"image/png","max_bytes":8388608}
{"type":"media.begin","request_id":"c56232df-e01a-4cf3-bfd3-e1a2ad46e4e4","mime":"image/png","size_bytes":195420}
{"type":"media.end","request_id":"c56232df-e01a-4cf3-bfd3-e1a2ad46e4e4"}
```

在 `begin` 和 `end` 之间发二进制帧。头部依次为 16 字节 UUID 和 4 字节大端块号，块号从零连续递增，后接最多 256 KiB 的图片字节。图块可与同连接上的普通事件、工具回执及其他图片分块交错。单个媒体请求的结果长度必须等于 `begin.size_bytes`，且实际编码须符合允许的 MIME 和像素限制。支持 `image/png`、`image/jpeg` 和 `image/webp`。Core 将校验后的原始编码交给模型端点，端点需要支持对应格式。适配器下载失败时发带同一请求 ID 和 `code` 的 `media.error`。

超时用 `timeout`，断线、连接替换和未协商媒体能力用 `unavailable`，引用过期用 `expired`，容量超限用 `too_large`，格式或模型能力不支持用 `unsupported`。伪造请求 ID 和旧连接帧无法完成请求；归属于当前请求的坏数据标为 `invalid`。单图失败只影响该段。二进制仅在传输和当前回合中短暂保存；SQLite 和日志只保留事件引用、状态和数值指标。

适配器主动推送完整附件会让未读群消息也走传输。Core 直连平台文件地址则需要理解每个平台的鉴权和下载规则。这版选择已认证 WS 按需传输，适配器负责平台下载，Core 按统一契约验证图片。

### 按需保存附件原件

能提供附件原始字节的适配器可以额外声明 `"media":{"attachments":true}`。此能力可独立于 `fetch` 协商。Core 在 `hello_ack.media` 中确认 `attachments:true`，并返回 `max_attachment_bytes:33554432` 和 `max_chunk_bytes:262144`。仅声明 `fetch:true` 的适配器仍可按原取图协议提供 PNG、JPEG 和 WebP 原件。

保存到工作区时，支持原件传输的适配器会收到带 `"kind":"attachment"` 的 `media.request`。适配器须按同一个账号、会话、事件 ID、段序号和不透明的 `media_ref` 查找其保存的原件。回复沿用 `media.begin`、连续编号的二进制帧和 `media.end`。`size_bytes` 必填，空文件可直接发起和结束长度为零的传输。`mime` 可省略。Core 校验字节总数和块顺序，按原样写入文件。单次附件传输最多 32 MiB，最长 120 秒。

在适配器角色模式下，保存原件使用 `authorization.standard["media.fetch"]`。请求含 `authorization`，其中有来源、发言人和已检查的策略修订号。参考客户端通过 `authorize` 复核后调用 `resolve_attachment(request)`，回调返回 `(mime, bytes)`，未知 MIME 可填 `None`。

## 4. 主模型配置与职责

```toml
[model]
provider = "openai"
# name 和 base_url 保留现有 DeepSeek 接入值
input_modalities = ["text", "image"]
```

把 `input_modalities` 加到现有的 `[model]` 段。缺省是 `["text"]`，使用管理台保存的聊天密钥或 `OPENAI_API_KEY`。以实际使用的服务地址和模型名为准。Core 交给 Rig 已校验的图片字节，Rig 通过 Chat Completions 的 `image_url` 内容段发送带 MIME 的 data URL。实际端点应能在同一请求中接收图文和工具定义，并在后续请求中读到对应的工具回执。端点拒绝请求时，记录不含内容的错误并沿用回合失败路径。切换到纯文本可改回 `["text"]`。

| 层 | 实现责任 |
| --- | --- |
| 外部适配器 | 将平台事件映射到 `content.parts`，保存平台下载信息，按认证连接的请求返回字节。 |
| `kira-gateway` | 在网关处理协商和帧，通过在线连接路由媒体请求，校验分块、文件类型和限额。 |
| `chat-core` | 组装按来源和位置排序的模型输入，决定取图时机、范围及失败状态。通过与供应商无关的接口请求图片，普通工具目录无需注册取图能力。 |
| `kira-ai` | 把正文编码为文字与真实图片内容段，为每条来源事件附上发言人和事件标识。输入放在用户消息中，后接已有的 assistant 工具调用及对应的工具回执，按原调用 ID 回放。缺失的图片使用带原因的文本占位，驱动不把平台下载信息和内部引用放进模型内容。 |

## 5. 排查图片只剩占位符

- 在 `host.started` 或最近的 `config.reloaded` 核对 `config_path` 与 `model_images`。生效值应为 `true`。只改 `[model].input_modalities` 可以热加载。如果同时修改了需要重启的设置，`config.pending_restart` 会分别列出当前值和请求值。
- `adapter.connected` 中的 `media_fetch=true` 表示已协商取图。对本轮选中的有效图片，网关实际发出请求后记录 `media.requested`。未协商时会出现 `media.resolved` 的 `unavailable`，并且没有 `media.requested`。
- `media.skipped` 的 `model_images_disabled` 表示当前模型配置只启用了文本。其他原因包括来源失效、未被本轮选中、格式不支持或元数据无效。`media.resolved` 的 `ready` 表示 Core 已收到并校验附件。日志使用默认的 `info` 级别即可查阅。

## 6. 交付与验收

拿到测试配置后，优先用合成短码图探测实际端点的图文与工具兼容性。本地模拟端点可以独立验证协议和请求编码。

1. 先完成内容段解析、按回合选图和 WS 拉取。模拟适配器验证旧版纯文本和重投回执、100 条未选中的群图零下载零调用、图片上限、超时、断线重连、跨会话冒用和撤回。验证双图中一张失败时仍有文字和另一张图。
2. 接入 Rig 并检查本地模拟供应商收到的原始请求。解码两张不同的图片，比较字节和顺序，确认图对应到正确的发言人和消息，文本只出现一次。单独测明确引用、纯文本配置、预算耗尽、沉默、调用 `message_send`，以及续步复用图片和关联工具回执。
3. 用实际 DeepSeek 端点做小规模验收。图片里用像素写入随机短码，文字、文件名和元数据均不提供短码。让模型用 `message_send` 复述短码，再验证调用一个测试工具并读回结果的路径。前两步验证实现，第三步确认当前端点确实读取像素且能继续完成 Kira 的对话。

后续语音、视频和文件沿用事件段、来源和按需传输。语音可接原生音频或转写，视频可接抽帧与音轨，文件可接保留页码的解析。每种处理器独立声明能力和资源用量。跨会话媒体通过显式授权的来源读取另行接入。
