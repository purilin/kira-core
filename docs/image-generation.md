# 图像生成

在管理台打开「配置 → 图像生成」，选择供应商、最低角色和每日上限，再打开开关并保存。绘图与聊天模型分别配置，例如聊天使用 DeepSeek，画图使用 AGY。设置支持热加载。

| 供应商 | 认证 | 工作方式 |
| --- | --- | --- |
| Antigravity · AGY | 使用管理台保存的 Antigravity 登录或 Gemini API Key，也支持服务环境的 `KIRA_GOOGLE_ACP_HOME` 和 `GEMINI_API_KEY` | 新建独立 ACP 会话，调用 AGY 的内置 `generate_image`。留空会话模型时由 AGY 选择。账号或模型套餐需要包含画图能力。 |
| OpenAI 兼容 | 在图像生成页保存单独的 API Key，或使用 `KIRA_IMAGE_API_KEY` | 文生图请求 `{base_url}/images/generations`，图生图请求 `{base_url}/images/edits`，读取 `data[0].b64_json` 或 `data[0].url`。默认模型为 `gpt-image-1`，默认 API 根地址为 `https://api.openai.com/v1`。 |

    [image_generation]
    enabled = true
    provider = "google_acp" # 或 "openai"
    daily_limit = 5
    min_role = "admin"
    timeout_secs = 120

## 图像密钥和升级

先保存 API 根地址，再保存该地址的图像密钥。密钥按完整地址分别保存，切回原地址可继续使用已保存的密钥。旧版 `.image-key` 文件缺少地址记录，升级后请核对地址并在网页重新保存一次。保存或移除密钥会清理旧文件。AGY 的账号和 Gemini 密钥保持原样。

`KIRA_IMAGE_API_KEY` 默认只用于 `https://api.openai.com/v1`。使用自定义服务时，可直接在网页为该地址保存密钥，或同时设置 `KIRA_IMAGE_BASE_URL` 为实际 API 根地址。

## 用参考图和文字改图 / 融合出图

把一张或多张图片和要求一起发给 Kira，例如「保留这只猫的花色，把背景换成下雪的森林」，或者「把图 1 的角色放到图 2 的场景里」。也可以先发图，随后引用它或说明要改哪几张。要继续修改已生成的图，可以让她使用上一次返回的工作区路径。原图不会被覆盖。

Core 的 `image_generate` 仍只要求 `prompt`。不带参考图时按原来的方式文生图。改图或融合参考图时支持传入 **1~4 张**参考图，支持单值与数组参数，并可混用会话图片与工作区图片（自动去重，总数不超过 4 张）。

| 参数 | 用途 | 额外条件 |
| --- | --- | --- |
| `image_id` / `image_ids` | 本会话单张或多张图片的 ID，例如 `img_18_0` 或 `["img_18_0","img_18_1"]`，可从消息、引用或 `history_search` 取得 | 平台支持取图，允许 `media.fetch`，Core 允许 `image_open`。无需先保存或让聊天模型看图。 |
| `reference_path` / `reference_paths` | 工作区单张或多张已保存图片的相对路径，例如 `generated/example.png` 或 `["generated/a.png","generated/b.png"]` | 允许 `workspace.read`，受工作区角色门槛限制，禁止访问 `sessions/`。 |

参考图会和文字一起发给配置的绘图供应商。支持 PNG、JPEG 和 WebP，单张最大 8 MiB / 1600 万像素，多图总大小上限 24 MiB。不要传网址、绝对路径或其他会话的图片 ID。原图失效、超过数量/体积上限或校验失败时不会请求供应商或占用绘图次数。发送到供应商后撤回无法收回已发送的数据。

AGY 使用隔离的临时目录，调用 `generate_image` 时用 AGY 原生参数 `Prompt`、`ImageName`、`AspectRatio` 和可选的 `ImagePaths`。Core 核对 ACP 回传的 `rawInput` 和 `args`，也兼容 `image_paths`、`imagePaths`。改图时必须逐项确认所有暂存的参考图路径，参数冲突或缺少确认时不保存结果。

单张参考图路径允许 `input/reference.png` 等等价写法，多张参考图按顺序暂存为 `input/reference_0.<ext>`、`input/reference_1.<ext>` 等。一次性授权核对绘图工具、调用 ID、图名和参考图列表。AGY 润色提示词、调整画幅或添加风格字段不会导致拒绝。若授权请求省略了参数，Core 可沿用同一调用 ID 已核对过的绘图请求。其他工具和长期授权仍会被拒绝。

空间紧张时，可以在发起绘图前将 AGY 专用 HOME 下的 `.gemini/antigravity-cli/generated_images` 或 `.gemini/antigravity/generated_images` 链接到已挂载的 TF 卡目录。Core 在启动绘图子进程前确定该目录的实际位置，跳过图片文件本身的软链接。每个候选目录最多扫描 16384 项。

OpenAI 兼容服务单图改图使用 multipart 表单的 `image` 文件字段，多图改图（`gpt-image-1` 等）使用 `image[]` 字段。DALL·E 2 和 3 仅支持单图改图且优先请求 `b64_json`。只提供网址时，允许从与绘图 API 同协议、同主机和同端口的地址取图，也支持以 `/` 开头的站内路径。例如 `base_url = "http://192.168.1.20:3000/v1"` 可返回 `/images/result.png` 或 `http://192.168.1.20:3000/images/result.png`。其他来源仍须使用公网 HTTPS 域名的 443 端口。下载不跟随跳转，不发送 API Key，收到图片后仍校验大小、格式与像素。编辑失败时 Core 不会自动重试文生图。

## 权限与额度

- `image_generate` 是 Core 工具。聊天里可以请求画一张图，模型可用 `prompt` 和可选的 `aspect_ratio` 调用。Core 校验返回的图片，把文件存入共享工作区 `generated/`，给模型返回相对路径。平台支持文件上传且允许本轮用户使用上传工具时，模型可以把结果发回当前会话。
- 默认关闭，最低角色为管理员。适配器提供角色和回合授权，旧适配器按访客处理。开启 Core 的严格角色模式后，现有平台可信角色上限也适用于画图。
- 严格模式下，旧表 `permissions.internal.min_role.image_generate` 与 `image_generation.min_role` 取较高值。「配置 → 全部权限」显示实际门槛。修改绘图权限或选择保留门槛并清理旧项，保存后只保留 `image_generation.min_role`。手工迁移请先把期望角色写到该项，再删除旧条目。平台发图仍需支持文件上传，并允许工作区读取和上传。
- 每日限额是跨会话、跨供应商共享的请求次数，按 UTC 日计算。Core 在尝试调用供应商前持久化占用额度，同一个动作只占一次。供应商失败或超时也计数。切换供应商沿用当天用量。设为 0 或关闭开关即可暂停。

Google 的内置画图工具见 [Antigravity 工具文档](https://antigravity.google/docs/sdk/tools/#web-tools-and-image-generation)，本地接入见 [Google ACP](google-acp.md)。
