# 通过 Google ACP 使用 Gemini

安装 [Google Antigravity CLI](https://antigravity.google/docs/cli/acp)，确认运行 chatd 的账号可以执行 `agy acp --help`。如果 agy 没在服务的 PATH 中，把 `KIRA_GOOGLE_ACP_BIN` 设为它的绝对路径。

在管理网页的「配置 → 模型与人格」选择「Google ACP · Antigravity」，点击「刷新可用模型」，选择列表中的模型标识和输入类型后保存。也可以手动输入 agy 返回的模型 ID。也可以在 `chatd config path` 显示的配置文件里更新 `[model]` 段。

```toml
[model]
provider = "google_acp"
name = "auto"
input_modalities = ["text", "image"]
```

`auto` 沿用 Antigravity 的默认模型。具体模型 ID 通过 ACP 会话的模型选项生效。如果 CLI 未暴露这个选项，可用 `auto` 或更新 agy。旧版 `flash` 和 `pro` 配置仍可使用。查询优先使用 ACP 会话的模型选项，兼容模式运行 `agy models`。只使用文字时设为 `["text"]`。图片仍可使用原有的按需或随消息读取方式，ACP 服务需要在握手时声明图片能力。原有的 `base_url`、采样参数和 `max_output_tokens` 会保存在配置里，切回 OpenAI 兼容后端时继续使用。切回时填入对应的模型 ID。

## 思考强度

在「配置 → 模型与人格」选好模型，点「思考强度 → 查询可用档位」。网页会显示当前账号下这个模型的默认档位和可选项。选择后保存，从下一轮生效。选「沿用模型默认值」可取消覆盖。查询只打开 ACP 会话，不发送聊天请求。

也可在 `[model]` 中填写 `acp_thinking_level = "high"`，值使用该模型实际提供的档位 ID。Core 先选择模型，再按会话返回的选项设置强度。如果升级 agy 或切换模型后原档位不可用，Core 会沿用当前档位继续回复，并记录 `model.acp_thinking_level_unavailable`。设置通过 ACP 会话生效。[Google 关于模型和思考强度的说明](https://antigravity.google/docs/ide/extensions/acp/#models-and-thinking-level)

## 认证

在模型设置点「使用 Google 账号登录」，打开网页给出的 Google 授权链接。登录后，把 Google 页面显示的一次性授权码粘贴到管理台，再点「完成账号登录」。授权链接五分钟内有效。成功后可直接刷新模型列表。登录状态由 agy 保存在数据库旁的 `<数据库文件名>.agy` 私有目录里，重启后继续使用。网页最近一次成功保存的认证方式优先。

如果启用了管理台，可以先启动 chatd，再配置 Google 认证。凭据缺失时，管理台与平台接入照常运行，模型处理等待凭据就绪。

- **网页填写 Gemini API Key**：在「配置 → 模型与人格」选择「Google ACP · Antigravity」，输入并点「保存 API Key」。保存后下一次模型调用与刷新模型列表会使用新凭据，重启也会保留。Key 保存在数据库旁的 `<数据库文件名>.gemini-key`，文件权限为 `0600`。管理 API 只返回配置状态。
- **环境变量**：已有部署可继续使用 `GEMINI_API_KEY`。使用网页保存的 Key 时，agy 使用隔离的临时 Antigravity 主目录。环境变量变更后重启 chatd。
- **终端账号登录**：也可以为运行 chatd 的系统账号创建一个专用的本地目录，以下示例使用当前账号的 `$HOME/.local/share/kira-google-acp`。登录后，通过 `KIRA_GOOGLE_ACP_HOME` 把同一个绝对路径传给 chatd。该目录包含 Google 登录状态，Antigravity 也可能在其中保存日志和会话。使用专用目录和专用服务账号，避免加载个人开发环境的授权、插件和 MCP 设置。

```sh
export KIRA_GOOGLE_ACP_HOME="$HOME/.local/share/kira-google-acp"
install -d -m 700 "$KIRA_GOOGLE_ACP_HOME"
env -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_CACHE_HOME -u XDG_STATE_HOME \
  HOME="$KIRA_GOOGLE_ACP_HOME" agy acp --login
```

登录行为与认证方式见 [Google ACP 官方文档](https://antigravity.google/docs/ide/extensions/acp/#authentication)。

## 聊天和工具

每个 Kira 模型步骤开启新的 ACP 会话，只传该步骤原本有权读取的上下文。多轮聊天历史和记忆继续由 Kira 管理。平台连接协议、注意力、外发与后台预算沿用现有逻辑。一个 ACP 步骤计为一次 Kira 模型调用，Google 的计费与额度由你的认证方式和账户决定。

工具定义和上次工具结果随 ACP 提示传入。允许正文回复的私聊可以在 JSON 的 `text` 字段给出单条答复并将 `calls` 留空。其他发言场景依照当前工具权限使用 `message_send`。其他工具也使用 JSON 提议调用，Kira 用原有的工具参数、权限和会话范围校验处理。ACP 自带的文件、终端及 MCP 权限请求保持关闭。切换后可以先发一条普通私聊，再试历史查询或看图。启动状态和模型错误可在 chatd 日志中查看。

## 可选的进程复用

在「配置 → 模型与人格」选择 Google ACP，打开「复用 AGY 进程」，或在已有的 `[model]` 下设置 `acp_reuse_process = true`。默认关闭。只适用于支持同一连接连续创建不同会话的 CLI 版本。

每个聊天工作线程最多缓存一个空闲进程。指令完全一致时复用进程和初始化握手，每次都请求新的会话 ID，拒绝使用重复的 ID。空闲 60 秒、完成 12 次调用、更换驱动设置或处理失败时释放。未确认完成的请求不会自动重放。若旧版本出现第二次请求失败，请关闭复用。单独的绘图流程不使用此缓存。
