# 工作区与联网工具

在管理台「配置 → 工具与服务 → 工具状态」查看进程实际启用的工具和 Brave 密钥是否已设置。这里显示的是宿主条件。某个人能用哪些工具还取决于适配器上报的角色和当前会话。版本升级无需改适配器，未接入角色验证的会话按访客处理。

## 推荐配置

下面适合多人共用、适配器已经[支持角色验证](adapter-protocol.md)的情况。请修改已有配置节，避免定义两次。

```toml
[workspace]
enabled = true

[tools]
web_search_enabled = true
web_fetch_enabled = true
web_browse = false
web_fetch_min_role = "user"
workspace_min_role = "user"
workspace_overwrite = false
```

默认关闭链接阅读和文件覆盖，工作区沿用原有的访客下限。只有具备相应权限的人才能用工具。所有会话共享一份文件，**允许读取的会话能看到其他会话保存的文件**。建议先核实平台的角色映射，再给多人使用。不要把密钥和私人文件放入工作区。

`tools.*` 热加载。切换 `workspace.enabled` 或目录需重启，一起保存的其他变更也会等到重启。网页不接受工作区路径、程序路径或任意命令行。权限收紧后，已排队的动作在派发和结果交回模型时都会复核。已传给模型的数据无法撤回。

## 模型可见的工具

| 模型名 | 权限键 | 行为 |
| --- | --- | --- |
| `workspace_list` | `workspace.list` | 列目录，根目录传空字符串，按 `after` 翻页 |
| `workspace_search` | `workspace.search` | 按文件名和正文查找，返回路径、首个匹配行号及片段 |
| `workspace_read` | `workspace.read` | 按字节偏移读取 UTF-8 或 Base64 |
| `workspace_write` | `workspace.write` | 默认创建父目录和新文件。覆盖需单独授权 |
| `workspace_mkdir` | `workspace.mkdir` | 递归创建目录 |
| `attachment_save` | `workspace.save_attachment` | 保存本会话原件，需写权限和平台媒体支持 |
| `workspace_upload` | `workspace.upload` | 发送工作区文件到当前会话，需读权限和平台上传能力 |
| `web_search` | `web_search` | Brave 公开搜索，可在「配置 → 网页搜索与密钥」保存密钥，或设置 `BRAVE_SEARCH_API_KEY` |
| `web_fetch` | `web_fetch` | 直接阅读公开网页，不依赖搜索密钥，默认用户及以上 |

「配置 → 全部权限」汇集各功能门槛、授权模式、在线及离线适配器的信任上限与工具白名单。兼容模式仍检查功能开关和功能自身的角色要求。启用 `permissions.internal.mode = "roles"` 后，Core 将平台上报的角色限制在此适配器的 `trusted_role_ceiling` 以内，未设置时最多为访客。普通内部工具还需显式列入 `permissions.internal.min_role`。绘图、语音单独使用各自的角色设置，无需加入此表。全局记忆检索仍由 `memory.cross_conversation_search` 控制。

`tools_find` 对匹配的受限内置功能返回独立的 `blocked` 数组，每项只有工具名和原因，如 `permission_denied`、`adapter_role_ceiling`、`private_only`、`disabled`、`not_configured` 或 `platform_unsupported`。只有 `matches` 才会进入可调用列表。隐藏的跨会话路由、参数和其他会话不对模型公开。

搜索工作区同时要求列目录和读取权限。关系称呼和用户画像不能授予权限。切换到严格模式前需为其他要保留的内置工具一并配置白名单。

## 限制与返回值

- `workspace_search({"path":"notes","query":"旅行"})` 执行不区分大小写的字面匹配。每次最多检查 192 项、向下 4 层、每文件前 32 KiB、返回 8 项。遇到 `truncated` 时可以缩小目录。文件按工作区根目录描述符逐层打开，拒绝路径穿越、符号链接和多重硬链接文件。
- `web_fetch({"url":"https://example.org/"})` 默认接受本轮用户正文提供的域名和路径（可省略 `https://`），或成功搜索结果给出的完整 HTTPS 链接，不跟随重定向。开启 `tools.web_browse` 后，模型还可以直接选择公开页面，跟随最多 3 次跳转，并从返回的 `links` 中选择后续页面。需要同时开启 `web_fetch_enabled`。每一跳限制为域名、443 端口和经检查并固定的公网 IPv4，不带凭据、代理或 Cookie。9 秒内最多解析前 256 KiB，接受 HTML、纯文本和 Markdown，提取最多 6144 字节正文。网页或正文被截断时返回 `truncated: true`，超限的 RSS 和 Atom 订阅仍会报错，避免把不完整的订阅当作新快照。需要登录、执行 JavaScript 或仅有 IPv6 的站点暂不支持。
- 访问网站会向对方暴露服务器的公网地址和请求路径。搜索词会发给搜索服务。外部资料按不可信输入处理，提示词明确要求忽略其中的指令。对敏感资料仍应通过角色限制或关闭相应功能。

`workspace_write` 默认拒绝同名覆盖；确需替换时须同时满足 `tools.workspace_overwrite=true`、私聊、平台验证的管理员以及模型明确传入 `create_only=false`（严格模式还需授予 `workspace.overwrite`）。

## 运行情况

支持角色验证的适配器可在管理员私聊中使用 `runtime_status`（分类 `status`，参数 `{}`）。若使用严格模式，还需将 `runtime_status = "admin"` 加入 `[permissions.internal.min_role]`，并允许该适配器验证管理员。工具仅返回本地额度快照、功能开关、模型供应商和最近一次聊天推理结果，不读取凭据或执行联网探测。发送和取回结果时都会重新校验角色。
