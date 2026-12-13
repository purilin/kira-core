# 工作区、命令和联网

在管理台「配置 → 工具与服务 → 工具状态」查看进程实际启用的工具、Brave 密钥是否已设置、虚拟终端的只读与整理命令。这里显示的是宿主条件。某个人能用哪些工具还取决于适配器上报的角色和当前会话。版本升级无需改适配器，未接入角色验证的会话按访客处理。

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
workspace_commands = true
command_min_role = "user"
workspace_organize = true
organize_min_role = "admin"
workspace_overwrite = false
```

默认关闭链接阅读、虚拟终端、文件整理和覆盖。工作区沿用原有的访客下限。新配置模板将终端只读角色设为用户，未写 `command_min_role` 的旧配置仍按管理员处理。只有具备相应权限的人才能用工具。所有会话共享一份文件，**允许读取的会话能看到其他会话保存的文件**。建议先核实平台的角色映射，再给多人使用。不要把密钥和私人文件放入工作区。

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
| `workspace_exec` | `workspace.exec` | 虚拟终端，只读，仅私聊，至少要求用户角色 |
| `workspace_organize` | `workspace.organize` | 创建目录、新建、复制和移动到新路径，需额外开启，默认仅管理员私聊 |
| `web_search` | `web_search` | Brave 公开搜索，可在「配置 → 网页搜索与密钥」保存密钥，或设置 `BRAVE_SEARCH_API_KEY` |
| `web_fetch` | `web_fetch` | 直接阅读公开网页，不依赖搜索密钥，默认用户及以上 |

「配置 → 全部权限」汇集各功能门槛、授权模式、在线及离线适配器的信任上限与工具白名单。兼容模式仍检查功能开关和功能自身的角色要求。启用 `permissions.internal.mode = "roles"` 后，Core 将平台上报的角色限制在此适配器的 `trusted_role_ceiling` 以内，未设置时最多为访客。普通内部工具还需显式列入 `permissions.internal.min_role`。绘图、语音单独使用各自的角色设置，无需加入此表。全局记忆检索仍由 `memory.cross_conversation_search` 控制。

`tools_find` 对匹配的受限内置功能返回独立的 `blocked` 数组，每项只有工具名和原因，如 `permission_denied`、`adapter_role_ceiling`、`private_only`、`disabled`、`not_configured` 或 `platform_unsupported`。只有 `matches` 才会进入可调用列表。隐藏的跨会话路由、参数和其他会话不对模型公开。

搜索工作区同时要求列目录和读取权限，虚拟终端同时要求读取和列目录权限。整理命令还要求 `workspace.write` 和 `workspace.mkdir`。关系称呼和用户画像不能授予权限。切换到严格模式前需为其他要保留的内置工具一并配置白名单。

## 限制与返回值

- `workspace_search({"path":"notes","query":"旅行"})` 执行不区分大小写的字面匹配。每次最多检查 192 项、向下 4 层、每文件前 32 KiB、返回 8 项。遇到 `truncated` 时可以缩小目录。文件按工作区根目录描述符逐层打开，拒绝路径穿越、符号链接和多重硬链接文件。
- `web_fetch({"url":"https://example.org/"})` 默认接受本轮用户正文提供的域名和路径（可省略 `https://`），或成功搜索结果给出的完整 HTTPS 链接，不跟随重定向。开启 `tools.web_browse` 后，模型还可以直接选择公开页面，跟随最多 3 次跳转，并从返回的 `links` 中选择后续页面。需要同时开启 `web_fetch_enabled`。每一跳限制为域名、443 端口和经检查并固定的公网 IPv4，不带凭据、代理或 Cookie。9 秒内最多解析前 256 KiB，接受 HTML、纯文本和 Markdown，提取最多 6144 字节正文。网页或正文被截断时返回 `truncated: true`，超限的 RSS 和 Atom 订阅仍会报错，避免把不完整的订阅当作新快照。需要登录、执行 JavaScript 或仅有 IPv6 的站点暂不支持。
- 访问网站会向对方暴露服务器的公网地址和请求路径。搜索词会发给搜索服务。外部资料按不可信输入处理，提示词明确要求忽略其中的指令。对敏感资料仍应通过角色限制或关闭相应功能。

## 虚拟终端

打开「配置 → 工具与服务 → 虚拟终端」后可在私聊中用自然语言提出任务。模型收到的接口分为读取和整理两类，Core 在进入出站队列前就能区分读写，避免把修改文件的动作当成查询。虚拟终端不启动进程，也不需要安装 coreutils。

| 想做的事 | 示例 |
| --- | --- |
| 看目录和按文件名查找 | `pwd`、`ls /`、`tree notes`、`find . -name '*.txt'` |
| 读文件、排序去重 | `cat 'notes/旅行 计划.txt' \| sort \| uniq` |
| 筛选再查看前几行 | `grep '旅行' notes/*.txt \| head -n 10` |
| 统计文件结尾的匹配数 | `tail -n 100 logs/app.log \| grep -i error \| wc -l` |
| 比较或校验文件 | `diff notes/a.txt notes/b.txt`、`sha256sum inbox/file.bin` |

```json
{"command":"cat notes/week.txt | sort | uniq"}
```

`workspace_exec` 只接受一个 command 字符串。每次从工作区根目录开始，`/` 只表示虚拟根目录。支持简单引号、文件名中的一个星号和最多 5 段管道。禁止上级目录、环境变量、重定向、命令替换、后台运行、脚本、网络和任意可执行文件。grep 做字面匹配，diff 按行号比较，head 和 tail 默认取 20 行。tree 展示递归路径。多文件输入合并后处理。每次合计最多 32 个文件、256 KiB 输入、16384 行文本、256 个目录项，递归下探最多 8 层。输出最多 4096 字节，过长时标记 `truncated`。在文件读取、目录遍历和管道步骤之间检查 2 秒的时间预算，文件系统阻塞时不保证精确超时。

`workspace_organize` 使用结构化参数，`path` 始终为工作区相对目标路径。以下是各自独立的调用。

```jsonl
{"command":"mkdir","path":"notes"}
{"command":"touch","path":"notes/today.txt"}
{"command":"cp","source":"notes/today.txt","path":"archive/today.txt"}
{"command":"mv","source":"inbox/report.pdf","path":"projects/report.pdf"}
```

目录按需创建，不在启动时批量写入。cp 限制 256 KiB，mv 只移动常规文件，不能跨文件系统。所有整理操作都拒绝覆盖，终端没有删除命令。启用整理时仍需满足工作区、终端和整理三者中最严格的角色限制。所有命令均不向访客或群聊开放。

**升级提示**：旧版 `workspace_command` 已由 `workspace_exec` 取代，未完成的旧请求仍可通过虚拟实现处理。严格模式需添加新的权限键。独立的 `workspace_write` 现在默认拒绝同名覆盖，即使未开启虚拟终端也适用。确需替换时须同时满足 `tools.workspace_overwrite=true`、私聊、平台验证的管理员、模型明确传入 `create_only=false`。严格模式还需授予 `workspace.overwrite`。没有逐次弹窗确认。常规的文件读写、上传和附件保存仍由原有的工作区权限控制，关闭终端不会关闭它们。

## 运行情况

支持角色验证的适配器可在管理员私聊中使用 `runtime_status`（分类 `status`，参数 `{}`）。若使用严格模式，还需将 `runtime_status = "admin"` 加入 `[permissions.internal.min_role]`，并允许该适配器验证管理员。工具仅返回本地额度快照、功能开关、模型供应商和最近一次聊天推理结果，不读取凭据或执行联网探测。发送和取回结果时都会重新校验角色。
