# 通过 Google ACP 使用 Gemini

安装 [Google Antigravity CLI](https://antigravity.google/docs/cli/acp)，确认运行 chatd 的账号可以执行 `agy acp --help`。如果 agy 没在服务的 PATH 中，把 `KIRA_GOOGLE_ACP_BIN` 设为它的绝对路径。

在管理网页的「配置 → 模型与人格」选择「Google ACP · Antigravity」，点击「刷新可用模型」，选择列表中的模型标识和输入类型后保存。也可以手动输入 agy 返回的模型 ID。也可以在 `chatd config path` 显示的配置文件里更新 `[model]` 段。

```toml
[model]
provider = "google_acp"
name = "auto"
input_modalities = ["text", "image"]
```

`auto` 沿用 Antigravity 的默认模型。可使用 ACP 会话报告的具体模型 ID，旧版 `flash` 和 `pro` 配置仍可使用。查询优先使用 ACP 会话的模型选项，兼容模式运行 `agy models`。只使用文字时设为 `["text"]`。图片仍可使用原有的按需或随消息读取方式，ACP 服务需要在握手时声明图片能力。原有的 `base_url`、采样参数和 `max_output_tokens` 会保存在配置里，切回 OpenAI 兼容后端时继续使用。切回时填入对应的模型 ID。

## 认证

任选一种方式。启动服务时把对应环境变量放进服务进程的环境，环境变量变更后重启 chatd。

- **Gemini API Key**：设置 `GEMINI_API_KEY`，通过现有的服务密钥管理方式注入。Kira 默认给 agy 分配临时主目录。
- **Google 账号**：为运行 chatd 的系统账号创建一个专用的本地目录，以下示例使用当前账号的 `$HOME/.local/share/kira-google-acp`。登录后，通过 `KIRA_GOOGLE_ACP_HOME` 把同一个绝对路径传给 chatd。该目录包含 Google 登录状态，Antigravity 也可能在其中保存日志和会话。使用专用目录和专用服务账号，避免加载个人开发环境的授权、插件和 MCP 设置。

```sh
export KIRA_GOOGLE_ACP_HOME="$HOME/.local/share/kira-google-acp"
install -d -m 700 "$KIRA_GOOGLE_ACP_HOME"
env -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_CACHE_HOME -u XDG_STATE_HOME \
  HOME="$KIRA_GOOGLE_ACP_HOME" agy acp --login
```

登录行为与认证方式见 [Google ACP 官方文档](https://antigravity.google/docs/ide/extensions/acp/#authentication)。

## 聊天和工具

每个 Kira 模型步骤开启新的 ACP 会话，只传该步骤原本有权读取的上下文。多轮聊天历史和记忆继续由 Kira 管理。平台连接协议、注意力、外发与后台预算沿用现有逻辑。一个 ACP 步骤计为一次 Kira 模型调用，Google 的计费与额度由你的认证方式和账户决定。

工具定义和上次工具结果随 ACP 提示传入。模型以 JSON 提议调用，Kira 用原有的工具参数、权限和会话范围校验处理。ACP 自带的文件、终端及 MCP 权限请求保持关闭。切换后可以先发一条普通私聊，再试历史查询或看图。启动状态和模型错误可在 chatd 日志中查看。
