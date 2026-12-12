# 工作区、命令和联网

在管理台「配置 → 工具与权限」查看进程实际启用的工具、Brave 密钥是否已设置、本机有哪些固定命令。这里显示的是宿主条件。某个人能用哪些工具还取决于适配器上报的角色和当前会话。版本升级无需改适配器，未接入角色验证的会话按访客处理。

## 推荐配置

下面适合多人共用、适配器已经[支持角色验证](adapter-protocol.md)的情况。请修改已有配置节，避免定义两次。

```toml
[workspace]
enabled = true

[tools]
web_search_enabled = true
web_fetch_enabled = true
web_fetch_min_role = "user"
workspace_min_role = "user"
workspace_commands = true
command_min_role = "admin"
```

默认关闭链接阅读、文件命令，工作区沿用原有的访客下限。只有具备相应权限的人才能用工具。所有会话共享一份文件，**允许读取的会话能看到其他会话保存的文件**。建议先核实平台的角色映射，再给多人使用。不要把密钥和私人文件放入工作区。

`tools.*` 热加载。切换 `workspace.enabled` 或目录需重启，一起保存的其他变更也会等到重启。网页不接受工作区路径、程序路径或任意命令行。权限收紧后，已排队的动作在派发和结果交回模型时都会复核。已传给模型的数据无法撤回。

## 模型可见的工具

| 模型名 | 权限键 | 行为 |
| --- | --- | --- |
| `workspace_list` | `workspace.list` | 列目录，根目录传空字符串，按 `after` 翻页 |
| `workspace_search` | `workspace.search` | 按文件名和正文查找，返回路径、首个匹配行号及片段 |
| `workspace_read` | `workspace.read` | 按字节偏移读取 UTF-8 或 Base64 |
| `workspace_write` | `workspace.write` | 写完整文件，`create_only=true` 可创建父目录且拒绝覆盖。旧调用默认覆盖 |
| `workspace_mkdir` | `workspace.mkdir` | 递归创建目录 |
| `attachment_save` | `workspace.save_attachment` | 保存本会话原件，需写权限和平台媒体支持 |
| `workspace_upload` | `workspace.upload` | 发送工作区文件到当前会话，需读权限和平台上传能力 |
| `workspace_command` | `workspace.command` | 仅私聊，默认管理员，即使修改下限也至少要求用户角色 |
| `web_search` | `web_search` | Brave 公开搜索，需要进程启动时提供 `BRAVE_SEARCH_API_KEY` |
| `web_fetch` | `web_fetch` | 直接阅读公开网页，不依赖搜索密钥，默认用户及以上 |

在 `permissions.internal.mode = "roles"` 下同时检查 `trusted_role_ceiling` 及每个工具的 `min_role` 白名单。搜索工作区同时要求列目录和读取权限，文件命令同时要求读取权限。关系称呼和用户画像不能授予权限。切换到严格模式前需为其他要保留的内置工具一并配置白名单。

## 限制与返回值

- `workspace_search({"path":"notes","query":"旅行"})` 执行不区分大小写的字面匹配。每次最多检查 192 项、向下 4 层、每文件前 32 KiB、返回 8 项。遇到 `truncated` 时可以缩小目录。文件按工作区根目录描述符逐层打开，拒绝路径穿越、符号链接和多重硬链接文件。
- `workspace_command({"path":"notes/week.txt","command":"wc"})` 返回行数、单词数、字节数。另有 `sha256sum`、`head`、`tail`，首尾各取 20 行。本机存在的命令才会展示。宿主选定绝对路径和固定参数，清空环境，只把不超过 256 KiB 的常规文件快照交给标准输入。进程限时 3 秒，输出最多 3072 字节。不调用 Shell，也不运行工作区内的脚本。
- `web_fetch({"url":"https://example.org/"})` 只接受本轮用户正文或成功搜索结果中出现的 HTTPS 链接。限制为域名、443 端口和经检查并固定的公网 IPv4，不跟随重定向，不带凭据、代理或 Cookie。9 秒内最多读取 256 KiB，接受 HTML、纯文本和 Markdown，提取最多 6144 字节正文。需要登录、执行 JavaScript 或仅有 IPv6 的站点暂不支持。
- 访问网站会向对方暴露服务器的公网地址和请求路径。搜索词会发给搜索服务。外部资料按不可信输入处理，提示词明确要求忽略其中的指令。对敏感资料仍应通过角色限制或关闭相应功能。
