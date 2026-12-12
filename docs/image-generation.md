# 图像生成

在管理台打开「配置 → 图像生成」，选择供应商、最低角色和每日上限，再打开开关并保存。绘图与聊天模型分别配置，例如聊天使用 DeepSeek，画图使用 AGY。设置支持热加载。

| 供应商 | 认证 | 工作方式 |
| --- | --- | --- |
| Antigravity · AGY | 使用管理台保存的 Antigravity 登录或 Gemini API Key，也支持服务环境的 `KIRA_GOOGLE_ACP_HOME` 和 `GEMINI_API_KEY` | 新建独立 ACP 会话，调用 AGY 的内置 `generate_image`。留空会话模型时由 AGY 选择。账号或模型套餐需要包含画图能力。 |
| OpenAI 兼容 | 在图像生成页保存单独的 API Key，或使用 `KIRA_IMAGE_API_KEY` | 请求 `{base_url}/images/generations`，读取 `data[0].b64_json`。默认模型为 `gpt-image-1`，默认 API 根地址为 `https://api.openai.com/v1`。 |

    [image_generation]
    enabled = true
    provider = "google_acp" # 或 "openai"
    daily_limit = 5
    min_role = "admin"
    timeout_secs = 120

- `image_generate` 是 Core 工具。聊天里可以请求画一张图，模型可用 `prompt` 和可选的 `aspect_ratio` 调用。Core 校验返回的图片，把文件存入共享工作区 `generated/`，给模型返回相对路径。平台支持文件上传且允许本轮用户使用上传工具时，模型可以把结果发回当前会话。
- 默认关闭，最低角色为管理员。适配器提供角色和回合授权，旧适配器按访客处理。开启 Core 的严格角色模式后，现有平台可信角色上限也适用于画图。
- 严格模式下，旧表 `permissions.internal.min_role.image_generate` 与 `image_generation.min_role` 取较高值。「配置 → 全部权限」显示实际门槛。修改绘图权限或选择保留门槛并清理旧项，保存后只保留 `image_generation.min_role`。手工迁移请先把期望角色写到该项，再删除旧条目。平台发图仍需支持文件上传，并允许工作区读取和上传。
- 每日限额是跨会话、跨供应商共享的请求次数，按 UTC 日计算。Core 在尝试调用供应商前持久化占用额度，同一个动作只占一次。供应商失败或超时也计数。切换供应商沿用当天用量。设为 0 或关闭开关即可暂停。

Google 的内置画图工具见 [Antigravity 工具文档](https://antigravity.google/docs/sdk/tools/#web-tools-and-image-generation)，本地接入见 [Google ACP](google-acp.md)。
