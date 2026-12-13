"use strict";

const $ = (id) => document.getElementById(id);
const svgNS = "http://www.w3.org/2000/svg";

function el(tag, className = "", text) {
  const element = document.createElement(tag);
  element.className = className;
  if (text !== undefined) element.textContent = text;
  return element;
}

function icon(name) {
  const svg = document.createElementNS(svgNS, "svg");
  const use = document.createElementNS(svgNS, "use");
  svg.classList.add("icon");
  svg.setAttribute("aria-hidden", "true");
  use.setAttribute("href", "#i-" + name);
  svg.append(use);
  return svg;
}

function button(text, className, onClick) {
  const control = el("button", "button " + className, text);
  control.type = "button";
  control.addEventListener("click", onClick);
  return control;
}

const views = {
  overview: ["运行概览", "查看聊天活动与平台连接。"],
  chat: ["聊天体验", "通过内置网页适配器连接 Kira。"],
  logs: ["运行日志", "按时间和模块查看近期运行记录。"],
  turns: ["回合调试", "从入站事件追踪模型回合、工具调用与平台动作。"],
  memories: ["记忆库", "按平台和会话查看情景、事实和聊天记录。"],
  relationships: ["关系图谱", "浏览对话里积累的关系及其来源。"],
  life: ["生活与日程", "所有会话共享一份虚拟作息。日程不会代替真实任务或发送提醒。"],
  clients: ["平台接入", "为每个外部适配器单独签发令牌，查看连接状态和账号数量。"],
  settings: ["配置", "管理对话、工具权限和运行方式。"],
};

const groups = [
  { id: "model", title: "模型与人格", icon: "chip", sections: [
    ["模型", ["model.provider", "model.name", "model.acp_thinking_level", "model.acp_reuse_process", "model.input_modalities", "model.image_read_mode", "model.max_output_tokens"]],
    ["核心人格", ["persona.system_prompt"]],
    ["采样", ["model.temperature", "model.top_p", "model.presence_penalty", "model.frequency_penalty"]],
  ] },
  { id: "tools", title: "工具与权限", icon: "key", sections: [
    ["身份与授权", ["permissions.internal.mode", "permissions.internal.trusted_role_ceiling"]],
    ["网页访问", ["tools.web_search_enabled", "tools.web_fetch_enabled", "tools.web_browse", "tools.web_fetch_min_role"]],
    ["共享工作区", ["workspace.enabled", "tools.workspace_min_role", "tools.workspace_overwrite"]],
    ["虚拟终端", ["tools.workspace_commands", "tools.command_min_role", "tools.workspace_organize", "tools.organize_min_role"]],
    ["工具白名单", ["permissions.internal.min_role"]],
  ] },
  { id: "expression", title: "语音与表情", icon: "sound", sections: [
    ["语音回复", ["tts.enabled", "tts.provider", "tts.voice", "tts.automatic", "tts.min_role", "tts.daily_limit"]],
    ["合成选项", ["tts.model", "tts.base_url", "tts.speed", "tts.timeout_secs"]],
  ]},
  { id: "drawing", title: "图像生成", icon: "spark", sections: [
    ["画图工具", ["image_generation.enabled", "image_generation.provider", "image_generation.daily_limit", "image_generation.min_role"]],
    ["供应商设置", ["image_generation.agy_model", "image_generation.model", "image_generation.base_url", "image_generation.timeout_secs"]],
  ] },
  { id: "attention", title: "回复与注意力", icon: "clock", sections: [
    ["回复节奏", ["attention.legacy_message_delivery", "attention.pace_replies", "attention.direct_quiet_ms", "attention.group_quiet_ms", "attention.max_batch_wait_ms", "attention.background_check_interval_secs"]],
    ["群聊注意力", ["attention.group_observation_calls_per_day", "attention.group_sleep_minutes", "attention.wake_keywords"]],
    ["回合限制", ["turn.parallel_conversations", "turn.max_model_calls", "turn.max_tool_calls", "turn.max_visible_tools"]],
    ["主动联系", ["social_contact.relationship_mode", "social_contact.quiet_start_hour", "social_contact.quiet_end_hour"]],
  ] },
  { id: "memory", title: "记忆与预算", icon: "stack", sections: [
    ["记忆", ["memory.cross_conversation_search", "memory.semantic_calls_per_day", "turn.history_items", "turn.history_bytes"]],
    ["每日额度", ["budget.total_cloud_calls_per_day", "budget.proactive_cloud_calls_per_day"]],
  ] },
  { id: "runtime", title: "运行", icon: "terminal", sections: [
    ["运行设置", ["timezone", "server.write_action_timeout_secs", "logging.level"]],
  ] },
];

const descriptions = {
  "turn.parallel_conversations": ["并行会话数", "同时等待模型回复的会话数。同一会话始终按顺序处理。", 1, 4],
  "permissions.internal.mode": ["授权模式", "兼容模式只检查各功能自身的权限。逐项授权还会限制平台可上报的最高角色，未授权的内部工具默认关闭。"],
  "permissions.internal.trusted_role_ceiling": ["平台信任上限", "限制每个适配器可授予的最高角色。实际身份由平台按机器人账号和用户 ID 核实。"],
  "permissions.internal.min_role": ["内部工具白名单", "选择最低角色即授权，留空表示禁用。绘图和语音各有独立权限，无需在这里重复授权。"],
  "tools.web_browse": ["自主浏览", "关闭时只读本轮提供的网址或搜索结果。开启后可自主选择公开网站和跟进链接，最多跟随 3 次安全跳转。请求会向所选网站暴露访问 IP 和网址参数。"],
  "tools.web_search_enabled": ["搜索公开网页", "使用 Brave Search 查找资料。启动前需设置 BRAVE_SEARCH_API_KEY。"],
  "tools.web_fetch_enabled": ["阅读链接", "直接提取公网 HTTPS 网页正文，无需搜索密钥。支持省略 https://，不携带登录凭据。"],
  "tools.web_fetch_min_role": ["网页阅读权限", "未声明角色的适配器按访客处理。"],
  "workspace.enabled": ["启用工作区", "对所有会话共用。关闭后也无法保存附件、上传文件或生成图片。修改后需重启。"],
  "tools.workspace_min_role": ["文件操作的最低角色", "影响列目录、搜索、读写、保存附件、上传和文件命令。工作区中的文件可被其他获准会话读取。"],
  "tools.workspace_overwrite": ["允许覆盖文件", "仅限已验证的管理员私聊，且必须在写文件时明确请求。关闭后只可新建。虚拟终端始终禁止覆盖。"],
  "tools.workspace_commands": ["启用虚拟终端", "仅限私聊。支持查找、筛选和比较，最多 5 段管道，合计读取 256 KiB。不能执行系统程序。"],
  "tools.workspace_organize": ["允许整理文件", "需先启用虚拟终端。允许创建目录、新建、复制和移动文件，不允许删除或覆盖。"],
  "tools.organize_min_role": ["整理文件的最低角色", "同时满足工作区、终端和整理权限。建议只授权给管理员。"],
  "tools.command_min_role": ["终端的最低角色", "与工作区角色取更高一级。未接入角色验证的适配器无法使用终端。"],
  "tts.enabled": ["启用语音", "仅对支持语音的适配器开放。将回复文字交给合成服务，失败时仍可发送文字。"],
  "tts.provider": ["合成服务", "切换时重置音色、模型和语速。密钥按服务与地址分别保存。"],
  "tts.voice": ["音色 ID", "Fish Audio 填声音模型的 reference_id，可留空。OpenAI 默认 coral。ElevenLabs 必填 voice_id。"],
  "tts.automatic": ["自主发语音", "允许 Kira 偶尔选择语音。关闭时仅响应平台的语音偏好。"],
  "tts.model": ["合成模型", "留空使用服务默认设置。Fish Audio 默认 s2-pro，可发语音时自动加载对应模型的语气和停顿示例。OpenAI 默认 gpt-4o-mini-tts，ElevenLabs 默认 eleven_multilingual_v2。"],
  "tts.base_url": ["兼容 API 地址", "留空使用 OpenAI，或填写含 /v1 的 HTTPS 地址。本机可用 HTTP。"],
  "tts.speed": ["朗读速度", "1 为原速，支持 0.5 到 2 倍速。ElevenLabs 会限制在 0.7 到 1.2。",0.5,2],
  "tts.daily_limit": ["每日合成次数", "试听与聊天共用，按 UTC 日重置。请求发出即计数，0 暂停。",0,10000],
  "tts.min_role": ["语音回复权限", "只对该角色及以上开放，未声明角色视作访客。"],
  "tts.timeout_secs": ["合成超时", "等待合成服务的秒数。",3,60],
  "image_generation.enabled": ["启用画图", "让符合权限的会话调用画图工具。生成的图片保存到工作区 generated/。"],
  "image_generation.provider": ["画图供应商", "独立于聊天模型，可在保存后切换。"],
  "image_generation.daily_limit": ["每日上限", "全局共享，按 UTC 日重置。供应商请求发出后计入额度。设为 0 暂停画图。", 0, 10000],
  "image_generation.min_role": ["绘图权限", "未上报角色时按访客处理。发送生成的图片还需要工作区上传权限。"],
  "image_generation.model": ["绘图模型", "OpenAI 兼容接口的图像模型 ID，留空使用 gpt-image-1。"],
  "image_generation.agy_model": ["AGY 会话模型", "留空由 AGY 自动选择。实际绘图由 AGY 内置图像模型完成。"],
  "image_generation.base_url": ["API 地址", "填写 API 根地址，如 https://api.openai.com/v1。留空使用 OpenAI。"],
  "image_generation.timeout_secs": ["生成超时", "每次供应商请求等待的秒数。", 15, 240],
  "model.provider": ["模型供应商", "使用兼容 OpenAI 的端点或本机的 Google Antigravity CLI。"],
  "model.name": ["模型名称", "填供应商提供的模型 ID。留空时只接收事件。"],
  "model.acp_reuse_process": ["复用 AGY 进程（实验）","仅相同指令复用，每次新建会话。空闲 60 秒后释放，旧版 CLI 不兼容时请关闭。"],
  "model.acp_thinking_level": ["思考强度", "按当前模型查询可用档位，保存后从下一轮生效。"],
  "model.input_modalities": ["输入类型", "启用图片前，确认端点支持图文与工具调用。"],
  "model.image_read_mode": ["读图方式", "可以按需打开，也可以随当前回合发送图片。"],
  "model.max_output_tokens": ["最大输出 token", "单次模型请求的输出上限。", 1, 65536],
  "model.temperature": ["Temperature", "留空时采用供应商默认值。", 0, 2],
  "model.top_p": ["Top P", "留空时采用供应商默认值。", 0, 1],
  "model.presence_penalty": ["Presence penalty", "调整模型引入新话题的倾向。", -2, 2],
  "model.frequency_penalty": ["Frequency penalty", "调整模型重复已有措辞的倾向。", -2, 2],
  "persona.system_prompt": ["核心人格", "查看和编辑人格原文。保存后从后续回合生效。"],
  "attention.legacy_message_delivery": ["旧适配器的消息处理", "仅影响没有指定 delivery 的聊天。新适配器可逐次指定自然对话或即时交互。"],
  "attention.pace_replies": ["启用回复节奏", "对合批会话按回复长度安排发送间隔。"],
  "attention.direct_quiet_ms": ["私聊静默窗口", "毫秒。末条消息后再等多久开始处理。", 0],
  "attention.group_quiet_ms": ["群聊静默窗口", "毫秒。末条消息后再等多久开始处理。", 0],
  "attention.wake_keywords": ["群聊唤醒词", "每行一个关键词。群聊正文包含关键词时会唤醒，英文匹配忽略大小写。留空关闭。"],
  "attention.group_observation_calls_per_day": ["每日群聊巡检上限", "计入主动额度。建议为私聊留出余量。0 不主动巡检，明确唤醒或互动时仍会参考同群前 5 分钟的近期消息。", 0],
  "attention.group_sleep_minutes": ["活跃群休眠时长", "分钟。她连续略过活跃群时暂时休眠。设为 0 可关闭。", 0],
  "attention.max_batch_wait_ms": ["最长合批等待", "毫秒。不能小于任一静默窗口。", 1],
  "attention.background_check_interval_secs": ["后台检查间隔", "秒。后台主动检查的最小间隔。", 1],
  "social_contact.relationship_mode": ["主动联系对象", "自动选择沿用配置文件中的旧名单。未设置名单时按熟人关系判断。"],
  "social_contact.quiet_start_hour": ["安静时段开始", "按生效时区填写 0 到 23 点。", 0, 23],
  "social_contact.quiet_end_hour": ["安静时段结束", "开始和结束相同时不限制时段。", 0, 23],
  "turn.max_model_calls": ["每轮模型调用上限", "包含最初回复和工具续步。", 1],
  "turn.max_tool_calls": ["每轮工具调用上限", "同一回合可处理的工具调用总数。", 1],
  "turn.max_visible_tools": ["模型可见工具上限", "每次模型请求最多附带的工具数。", 1],
  "memory.cross_conversation_search": ["跨会话记忆查询", "开启后，所有会话可查询跨平台聊天与记忆，私聊也能带入少量不含群名和正文的近期本人活动。"],
  "memory.semantic_calls_per_day": ["每日空闲整理额度", "计入总额度。设为 0 时关闭模型整理。", 0],
  "turn.history_items": ["近期历史条数", "加入回合上下文的最大条数。", 1, 64],
  "turn.history_bytes": ["近期历史字节数", "加入回合上下文的大小上限。", 1024, 65536],
  "budget.total_cloud_calls_per_day": ["每日调用总额度", "按 UTC 日计数，包括前台、主动和后台调用。", 0],
  "budget.proactive_cloud_calls_per_day": ["每日主动调用额度", "私聊主动联系和群聊巡检共用，计入总额度。0 关闭两者，仍可响应互动。", 0],
  "timezone": ["时区", "使用 IANA 时区名，例如 Asia/Shanghai。留空时沿用运行默认值。"],
  "server.write_action_timeout_secs": ["平台写入超时", "秒。用于等待平台确认写动作。", 1, 120],
  "logging.level": ["日志级别", "更详细的级别会记录更多运行元数据。"],
};

const roles = [["guest", "访客及以上"], ["user", "用户及以上"], ["admin", "仅管理员"]];
const options = {
  "permissions.internal.mode": [["legacy","兼容模式"],["roles","逐项授权"]],
  "attention.legacy_message_delivery": [["as_hint","按唤醒提示兼容旧行为"],["conversational","统一按自然对话合批"]],
  "tools.web_fetch_min_role": roles,
  "tools.workspace_min_role": roles,
  "tools.command_min_role": roles.slice(1),
  "tools.organize_min_role": roles.slice(1),
  "tts.provider": [["fish_audio","Fish Audio"],["openai","OpenAI 兼容"],["elevenlabs","ElevenLabs"]],
  "tts.min_role": roles,
  "image_generation.provider": [["google_acp", "Antigravity · AGY"], ["openai", "OpenAI 兼容"]],
  "image_generation.min_role": roles,
  "social_contact.relationship_mode": [[null, "自动"], [true, "按熟人关系"], [false, "按配置文件名单"]],
  "model.provider": [["openai", "OpenAI 兼容"], ["google_acp", "Google ACP · Antigravity"]],
  "model.input_modalities": [[["text"], "仅文本"], [["text", "image"], "文本和图片"]],
  "model.image_read_mode": [["on_demand", "按需打开"], ["inline", "随回合传入"]],
  "logging.level": [["trace", "Trace"], ["debug", "Debug"], ["info", "Info"], ["warn", "Warn"], ["error", "Error"], ["off", "关闭"]],
};

const openAiOnly = new Set([
  "model.max_output_tokens", "model.temperature", "model.top_p",
  "model.presence_penalty", "model.frequency_penalty",
]);

const state = {
  token: "", view: "overview", group: "model", schema: new Map(),
  config: null, etag: "", baseEtag: "", stale: false,
  draft: new Map(), invalid: new Set(), saving: false, refreshing: false,
  turns: [], nextTurn: null, selectedTurn: null, detailVersion: 0, listVersion: 0,
  turnFilters: {}, jumpEvent: null, jumpTurn: null,
};

const errorTexts = {
  unauthorized: "令牌无效或已过期。",
  read_only: "当前令牌只有读取权限。",
  stale_config: "配置已被另一处修改。加载磁盘版本后再确认保存。",
  invalid_config: "配置校验失败。检查各项取值及额度、静默窗口之间的约束。",
  invalid_field: "该字段的值不符合接口要求。",
  config_not_regular: "配置文件由外部工具管理。请在文件来源处修改。",
  not_found: "未找到这条记录。",
  invalid_memory: "内容或长度不符合该记录的要求。",
  memory_conflict: "记录已被修改，或同一会话中已有相同关系。请刷新后再试。",
  adapter_offline: "适配器已离线，请等它重新连接后刷新。",
  adapter_config_unsupported: "适配器未开放此范围的配置。",
  adapter_account_unknown: "当前连接没有此账号，请刷新平台列表。",
  adapter_config_busy: "适配器正在处理其他配置请求，请稍后重试。",
  adapter_config_large: "改动内容太大，请分批保存。",
  adapter_config_timeout: "读取配置超时，请检查适配器连接。",
  adapter_config_invalid: "适配器返回的配置不符合规范，已停止加载。",
  adapter_config_rejected: "适配器拒绝了这些改动，请核对字段和取值范围。",
  adapter_save_failed: "适配器未能写入配置，请检查文件权限。",
  adapter_save_unknown: "未收到可靠的保存结果。请重新读取并核对，系统不会自动重发。",
  duplicate_client: "这个名称已经用过了。请选择其他名称，或为已有适配器更换令牌。",
  invalid_client_label: "请使用 1 至 80 个字符的名称，不能使用内置名称 Kira Web。",
  origin_rejected: "管理接口拒绝了当前页面来源。",
};

async function request(path, { method = "GET", body, etag, token = state.token } = {}) {
  const headers = new Headers({ Accept: "application/json", Authorization: "Bearer " + token });
  if (etag) headers.set("If-Match", etag);
  if (body !== undefined) headers.set("Content-Type", "application/json");
  let response;
  try {
    response = await fetch("/admin/v1" + path, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
      cache: "no-store", credentials: "same-origin",
    });
  } catch {
    throw new Error("无法连接管理接口。请确认 chatd 正在运行。");
  }
  const data = await response.json();
  if (!response.ok) {
    const error = new Error(errorTexts[data.error?.code] || "请求失败（HTTP " + response.status + "）。");
    error.code = data.error?.code;
    error.field = data.error?.field;
    throw error;
  }
  return { data, etag: response.headers.get("ETag") };
}

function setNotice(text, tone = "") {
  const notice = $("notice");
  notice.hidden = !text;
  notice.textContent = text;
  notice.className = "notice " + tone;
}

function updateConnection() {
  const connected = Boolean(state.config);
  $("access-badge").className = "badge " + (connected ? "good" : "neutral");
  $("access-badge").replaceChildren(el("span", "status-dot"), connected ? (state.config.can_write ? "已连接 · 读写" : "已连接 · 只读") : "未连接");
  $("connection-state").textContent = connected ? "已连接" : "未连接";
  $("disconnect").hidden = !connected;
  $("refresh").disabled = !connected || state.saving || state.refreshing;
}

function showView() {
  document.body.dataset.view = state.view;
  document.body.classList.toggle("signed-in",Boolean(state.config));
  const [title, summary] = views[state.view];
  $("breadcrumb").textContent = title;
  $("page-title").textContent = title;
  $("page-summary").textContent = summary;
  for (const link of document.querySelectorAll("a[data-view]")) {
    if (link.dataset.view === state.view) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
  $("disconnected").hidden = Boolean(state.config);
  for (const name of Object.keys(views)) {
    const section = $(name + "-view");
    const hidden = state.view !== name || !state.config;
    if (section.hidden && !hidden && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      section.animate([{ opacity: .55, transform: "translateY(4px)" }, { opacity: 1, transform: "none" }],
        { duration: 150, easing: "ease-out" });
    }
    section.hidden = hidden;
  }
}

function loadView() {
  const name = location.hash.slice(1);
  const view = Object.hasOwn(views, name) ? name : "overview";
  if (view !== state.view && ["memories", "relationships"].includes(state.view) && !leaveMemoryEditor()) {
    location.hash = state.view;
    return;
  }
  if (state.view === "life" && view !== "life") { if (!lifePanel.canLeave()) {location.hash = "life"; return;} lifePanel.reset(); }
  if (state.view === "clients" && view !== "clients") {
    if (!adapterEditor.canLeave()) { location.hash = "clients"; return; }
    clientPanel.reset();
  }
  state.view = view;
  showView();
  if (!state.config) return;
  if (state.view === "overview") showOverview();
  else if (state.view === "chat") chatPanel.open();
  else if (state.view === "life") lifePanel.load();
  else if (state.view === "clients") clientPanel.load();
  else if (state.view === "logs") showLogs();
  else if (state.view === "turns") {
    showTurnScopes();
    const source = state.jumpEvent;
    const turn = state.jumpTurn;
    state.jumpEvent = null;
    state.jumpTurn = null;
    if (source) {
      $("event-id").value = String(source);
      loadTurns(false,false).then(() => { if (state.view === "turns") inspectIncoming(String(source)); });
    } else if (turn) {
      loadTurns(false,false).then(() => { if (state.view === "turns") inspectTurn(turn); });
    } else loadTurns();
  }
  else if (state.view === "settings") renderSettings();
  else loadMemoryConsole(state.view);
}

function openConnect() {
  if (state.saving || $("connect-dialog").open) return;
  $("connect-error").hidden = true;
  $("token").value = "";
  $("connect-dialog").showModal();
  $("token").focus();
}

function mustDiscard() {
  return (state.draft.size || memoryConsole.dirty) && !window.confirm("还有未保存的更改。确认丢弃？");
}

$("connect-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (mustDiscard()) return;
  const token = $("token").value.trim();
  if (!token) return;
  $("connect-submit").disabled = true;
  $("connect-error").hidden = true;
  try {
    await connect(token, $("remember-token").checked, () => $("connect-dialog").open);
  } catch (error) {
    $("connect-error").textContent = error.message;
    $("connect-error").hidden = false;
  } finally {
    $("connect-submit").disabled = false;
  }
});

const tokenKey = "kira-admin-token";
function rememberToken(value) {
  try {
    if (value) localStorage.setItem(tokenKey, value);
    else localStorage.removeItem(tokenKey);
  } catch {}
}
function storedToken() {
  try { return localStorage.getItem(tokenKey); } catch { return null; }
}

async function connect(token, remember, current = () => !state.config) {
    const [config, schema] = await Promise.all([
      request("/config", { token }), request("/config/schema", { token }),
    ]);
    if (!current()) return;
    resetMemoryConsole();
    chatPanel.reset();
    resetOperations();
    rememberToken(remember ? token : "");
    state.token = token;
    state.schema = new Map(schema.data.items.map((item) => [item.path, item]));
    applyConfig(config, true);
    $("token").value = "";
    $("connect-dialog").close();
    setNotice("");
    loadView();
}

function applyConfig(response, reset = false) {
  state.config = response.data;
  state.etag = response.etag || "";
  if (reset) {
    state.draft.clear();
    state.invalid.clear();
    state.baseEtag = state.etag;
  }
  state.stale = Boolean(state.draft.size && state.baseEtag !== state.etag);
  updateConnection();
}

$("disconnect").addEventListener("click", () => {
  if (state.saving || mustDiscard()) return;
  chatPanel.reset();
  lifePanel.reset();
  clientPanel.reset();
  rememberToken("");
  state.token = "";
  resetOperations();
  state.config = null;
  state.schema.clear();
  state.turns = [];
  state.turnFilters = {};
  state.nextTurn = null;
  state.draft.clear();
  state.invalid.clear();
  state.selectedTurn = null;
  state.detailVersion++;
  state.listVersion++;
  resetMemoryConsole();
  // Remove data from the DOM when the credential is discarded.
  for (const id of ["settings-content", "settings-status", "overview-view", "logs-view", "turn-scopes", "turn-list", "turn-detail"]) $(id).replaceChildren();
  $("connect-dialog").close();
  setNotice("");
  updateConnection();
  showView();
});

function formatTime(ms) {
  if (!ms) return "—";
  return zonedTime(ms, { dateStyle: "short", timeStyle: "medium" });
}

const outcomes = {
  action_recorded: "已生成动作", silent: "未回复", waiting: "等待事件", succeeded: "成功",
  rejected: "已拒绝", unknown: "结果未知", pending: "待处理", in_flight: "等待平台确认",
  completed: "模型已返回", timeout: "模型请求超时", rate_limited: "模型请求限流",
  authentication: "模型认证或权限失败", provider_unavailable: "模型服务暂不可用", request_failed: "模型请求失败",
  superseded: "已被替代", recorded: "已收件", provider_failed: "模型请求失败", incomplete: "模型输出不完整",
  memory_source_invalid: "记忆来源已失效", waiting_for_actions: "等待动作",
  contact_claimed: "主动联系待处理", stopped: "已停止",
};

function routeLabel({delivery,read_reason}) {
  const reason = {wake:"明确唤醒",interactive:"直接互动",private:"私聊自动关注",watched:"关注命中",focused:"会话聚焦",observation:"后台巡检"};
  const mode = {immediate:"即时处理",conversational:"自然对话"};
  return [reason[read_reason],mode[delivery]].filter(Boolean).join(" · ");
}
function timeSpan(ms) {
  return ms < 1000 ? Math.max(0,ms)+" 毫秒" : +(ms/1000).toFixed(2)+" 秒";
}
function deliveryHint(room, mode, get = path => state.config.effective[path]) {
  if (mode === "immediate") return "逐次处理，跳过合批和模拟打字。";
  if (mode === "background") {
    if (!get("attention.group_observation_calls_per_day")) return "不主动巡检。@Kira 时会参考同群前 5 分钟的近期消息。";
    if (!get("budget.proactive_cloud_calls_per_day")) return "主动额度为 0，巡检关闭。关注、聚焦或 @ 仍可触发。";
    const interval = get("attention.background_check_interval_secs");
    return "可由关注或聚焦触发，巡检间隔至少 "+(interval%60 ? interval+" 秒" : interval/60+" 分钟")+"。";
  }
  const quiet = get("attention."+room+"_quiet_ms");
  return (mode === "wake" ? "明确唤醒 · " : "") + (quiet ? "停顿 "+timeSpan(quiet)+" 后合读，最长等 "+timeSpan(get("attention.max_batch_wait_ms")) : "不等待停顿，可合读已到消息") +
    (get("attention.pace_replies") ? "，按回复长度延迟发送。" : "，生成后直接发送。");
}

function readingGuide() {
  const guide = el("section","card reading-guide");
  const heading = el("div","panel-heading");
  heading.append(el("h2","","如何读消息"));
  const link = el("a","","去聊天测试 →");
  link.href = "#chat";
  heading.append(link);
  guide.append(heading);
  const list = el("div","read-paths");
  for (const [title,room,mode,symbol] of [
    ["自然私聊","direct","interactive","clock"],["群聊后台","group","background","inbox"],["即时交互","direct","immediate","spark"]
  ]) {
    const item = el("div");
    const name = el("strong","",title);
    name.prepend(icon(symbol));
    const hint = el("p");
    const refresh = () => {
      hint.textContent = mode === "immediate" ? "由适配器逐次指定。桌宠等操作跳过合批与模拟打字，仍可沉默。" : deliveryHint(room,mode,draftValue);
    };
    refresh();
    guide.addEventListener("draftchange",refresh);
    item.append(name,hint);
    list.append(item);
  }
  guide.append(list);
  return guide;
}

function statusBadge(status) {
  const tone = status === "succeeded" || status === "action_recorded" ? "good"
    : status === "rejected" || status === "provider_failed" || status?.endsWith("_failed") ? "danger"
      : ["pending", "unknown", "waiting", "in_flight"].includes(status) ? "warn" : "neutral";
  return el("span", "badge " + tone, outcomes[status] || status || "—");
}

function valuesEqual(left, right) {
  if (Array.isArray(left) && Array.isArray(right)) {
    return JSON.stringify([...left].sort()) === JSON.stringify([...right].sort());
  }
  if (left && right && typeof left === "object" && typeof right === "object") {
    return Object.keys(left).length === Object.keys(right).length
      && Object.keys(left).every(key => Object.hasOwn(right,key) && left[key] === right[key]);
  }
  return left === right;
}

function defaultValue(path) {
  return state.schema.get(path)?.default ?? null;
}

function draftValue(path) {
  if (state.draft.has(path)) return state.draft.get(path) ?? defaultValue(path);
  if (state.config.configured && Object.hasOwn(state.config.configured, path)) return state.config.configured[path];
  return state.config.effective?.[path] ?? defaultValue(path);
}

function getDescription(path) {
  if (usesGoogleAcp()) {
    if (path === "model.provider") {
      return ["模型供应商", "在 chatd 所在机器安装 agy。可在这里用 Google 账号授权，或保存 Gemini API Key。"];
    }
    if (path === "model.name") return ["Antigravity 模型", "选择自动、服务账号可用的模型，或直接输入模型标识。"];
    if (path === "model.input_modalities") return ["输入类型", "使用图片需要 Antigravity 在 ACP 握手时声明支持图片。"];
  }
  return descriptions[path] || [path, ""];
}

function usesGoogleAcp() {
  return draftValue("model.provider") === "google_acp";
}

function settingApplies(path) {
  if (path === "tts.base_url") return draftValue("tts.provider") === "openai";
  if (path === "image_generation.agy_model") return draftValue("image_generation.provider") === "google_acp";
  if (path === "image_generation.base_url" || path === "image_generation.model") {
    return draftValue("image_generation.provider") === "openai";
  }
  if (path === "model.acp_thinking_level" || path === "model.acp_reuse_process") return usesGoogleAcp();
  return !openAiOnly.has(path) || !usesGoogleAcp();
}

function changeProvider(value) {
  const previous = draftValue("model.provider");
  updateDraft("model.provider", value);
  const next = draftValue("model.provider");
  if (previous !== next) {
    const configured = state.config.configured;
    const modelName = next === configured?.["model.provider"] ? configured["model.name"]
      : next === "google_acp" ? "auto" : "";
    updateDraft("model.name", modelName);
  }
  renderSettings();
  $("model.provider")?.focus();
}

function updateDraft(path, value, invalid = false) {
  if (!state.draft.size) state.baseEtag = state.etag;
  const configured = state.config.configured ?? {};
  const active = Object.hasOwn(configured, path) ? configured[path] : defaultValue(path);
  const exists = (state.config.configured_paths || []).includes(path);
  if (value === null ? !exists : valuesEqual(value, active)) state.draft.delete(path);
  else state.draft.set(path, value);
  if (invalid) state.invalid.add(path);
  else state.invalid.delete(path);
  state.stale = Boolean(state.draft.size && state.baseEtag !== state.etag);
  updateSaveBar();
}

function updateSaveBar() {
  document.querySelector(".reading-guide")?.dispatchEvent(new Event("draftchange"));
  const count = [...state.draft.keys()].filter(settingApplies).length;
  $("save-summary").textContent = state.saving ? "正在保存…"
    : state.stale ? count + " 项修改等待确认"
      : count ? count + " 项待保存" : "没有待保存的更改";
  $("discard").disabled = !state.draft.size || state.saving;
  $("save").disabled = !count || [...state.invalid].some(settingApplies) || state.stale || !state.config?.can_write
    || !state.config.configured || !state.etag || state.saving;
  updateConnection();
}

function renderField(path) {
  const schema = state.schema.get(path);
  const [title, detail, min, max] = getDescription(path);
  const googleName = path === "model.name" && usesGoogleAcp();
  const thinkingLevel = path === "model.acp_thinking_level";
  const choices = thinkingLevel ? [[null, "沿用模型默认值"]] : options[path];
  const keywords = path === "attention.wake_keywords";
  const readOnly = !state.config.can_write || !state.config.configured || state.saving;
  if (schema.type === "object") return permissionMap(path, title, detail, readOnly);
  const field = el("div", "field" + (schema.multiline || keywords ? " wide" : ""));
  field.dataset.path = path;
  const info = el("div");
  const label = el("label", "", title);
  label.htmlFor = path;
  const note = el("p", "", detail);
  note.id = path + "-hint";
  info.append(label, note);
  permissionHints(info, path, readOnly);
  if (schema.redacted) {
    info.append(el("p", "", "使用写令牌连接后可查看和编辑此项。"));
    field.append(info);
    return field;
  }
  const effective = path === "timezone" ? state.config.timezone_effective
    : path === "social_contact.relationship_mode" ? state.config.relationship_mode_effective
      : state.config.effective?.[path];
  const display = (value) => choices?.find(([choice]) => valuesEqual(choice, value))?.[1]
    ?? (typeof value === "boolean" ? (value ? "开启" : "关闭")
      : Array.isArray(value) ? value.join("、") : (value === "" ? "未填写" : value ?? "默认"));
  const pending = state.config.configured && !valuesEqual(state.config.effective?.[path], state.config.configured[path]);
  const current = el("p", pending ? "effective-value" : "", "当前生效 · " + display(effective));
  if (!schema.multiline) {
    info.append(current);
    const technical = el("details", "setting-details");
    technical.append(el("summary", "", "配置详情"), el("code", "", path), el("p", "", "默认值 · " + display(defaultValue(path))));
    info.append(technical);
  } else if (pending) {
    const applied = el("details", "applied-persona");
    applied.append(el("summary", "", "查看当前生效的人格原文"), el("pre", "memory-text", effective));
    info.append(applied);
  }
  if (path === "model.provider" && effective === "openai") {
    info.append(el("p", "", state.config.custom_endpoint_effective ? "当前使用自定义 API 地址" : "当前使用默认 API 地址"));
  }
  const control = el("div", "field-control");
  const origin = el("p", "setting-origin");
  const error = el("p", "field-error");
  error.id = path + "-error";
  error.hidden = true;
  const value = draftValue(path);
  let input;
  if (schema.type === "boolean" && !choices) {
    const toggle = el("div", "switch");
    input = el("input");
    input.type = "checkbox";
    input.setAttribute("role", "switch");
    input.checked = value === true;
    toggle.append(input, el("span"));
    control.append(toggle);
  } else if (choices) {
    input = el("select", "field-input");
    for (const [optionValue, optionLabel] of choices) {
      const option = el("option", "", optionLabel);
      option.value = JSON.stringify(optionValue);
      option.selected = valuesEqual(optionValue, value);
      input.append(option);
    }
    control.append(input);
  } else {
    input = el(schema.multiline || keywords ? "textarea" : "input", "field-input");
    if (schema.type === "number" || schema.type === "integer") {
      input.type = "number";
      input.classList.add("number");
      input.step = schema.type === "integer" ? "1" : "any";
      if (min !== undefined) input.min = min;
      if (max !== undefined) input.max = max;
      if (schema.type === "integer") input.required = true;
    }
    input.value = keywords ? (value || []).join("\n") : value ?? "";
    input.placeholder = path === "model.name" ? "例如 deepseek-chat" : "使用默认值";
    control.append(input);
  }
  if (googleName) bindGooglePicker(control, input, readOnly);
  if (thinkingLevel) bindThinkingLevels(control, input);
  if (path === "model.provider" && usesGoogleAcp()) control.append(googleCredentials());
  input.id = path;
  input.disabled = readOnly;
  input.setAttribute("aria-describedby", note.id + " " + error.id);

  const reset = button("恢复默认", "reset", () => {
    if (path === "model.provider") {
      changeProvider(null);
      return;
    }
    updateDraft(path, null);
    if (path === "tts.provider") {
      for (const key of ["tts.model","tts.voice","tts.speed"]) updateDraft(key,null);
    }
    renderSettings();
    $(path)?.focus();
  });
  function reflectField() {
    current.hidden = !pending && !state.draft.has(path) && !readOnly;
    field.classList.toggle("dirty", state.draft.has(path));
    field.classList.toggle("invalid", state.invalid.has(path));
    input.setAttribute("aria-invalid", String(state.invalid.has(path)));
    error.hidden = !state.invalid.has(path);
    error.textContent = state.invalid.has(path)
      ? (keywords ? "最多 64 个关键词，每个最多 128 字节。" : schema.multiline ? "请输入人格内容，或选择恢复默认。" : "请输入允许范围内的值。") : "";
    const declared = (state.config.configured_paths || []).includes(path);
    origin.textContent = !state.config.configured ? "显示运行值 · 磁盘配置无效"
      : state.draft.has(path) ? (state.draft.get(path) === null ? "恢复默认 · 待保存" : "修改待保存")
      : pending ? "磁盘值 · 待生效" : declared ? "来自配置文件" : "使用默认值";
    reset.hidden = readOnly || (!declared && !state.draft.has(path)) || (declared && state.draft.has(path) && state.draft.get(path) === null);
  }
  input.addEventListener("input", () => {
    let value;
    let invalid = false;
    if (choices) value = JSON.parse(input.value);
    else if (schema.type === "boolean") value = input.checked;
    else if (schema.type === "number" || schema.type === "integer") {
      value = input.value === "" ? null : Number(input.value);
      invalid = input.validity.badInput || !input.validity.valid;
      if (!Number.isFinite(value) && value !== null) invalid = true;
    } else if (keywords) {
      value = [...new Set(input.value.split(/\r?\n/).map(word => word.trim()).filter(Boolean))];
      invalid = value.length > 64 || value.some(word => new TextEncoder().encode(word).length > 128);
    } else {
      const optional = ["tts.model","tts.voice","tts.base_url","timezone", "image_generation.agy_model", "image_generation.model", "image_generation.base_url"].includes(path);
      value = optional ? input.value.trim() || null : input.value;
      invalid = path === "persona.system_prompt" && !input.value.trim()
        || googleName && value !== "" && !/^[A-Za-z0-9][A-Za-z0-9_.:/-]{0,127}$/.test(value);
    }
    if (path === "model.provider") {
      changeProvider(value);
      return;
    }
    updateDraft(path, value, invalid);
    if (path === "permissions.internal.mode") {
      renderSettings();
      $(path)?.focus();
      return;
    }
    if (path.startsWith("tts.")) document.querySelector(".speech-controls.expression-body")?.dispatchEvent(new Event("draftchange"));
    if (path === "tts.provider") {
      for (const key of ["tts.model","tts.voice","tts.speed"]) updateDraft(key,null);
    }
    if (path === "image_generation.provider" || path === "tts.provider") {
      renderSettings();
      $(path)?.focus();
      return;
    }
    if (googleName) $("model.acp_thinking_level")?.dispatchEvent(new Event("modelchange"));
    // Keep a temporarily invalid field visible and block saving until it is corrected.
    if (invalid && !state.draft.has(path)) state.draft.set(path, value);
    updateSaveBar();
    reflectField();
  });
  reflectField();
  control.append(origin, error, reset);
  field.append(info, control);
  return field;
}

function renderDrawingStatus() {
  const usage = state.config.image_generation_usage;
  const effective = state.config.effective;
  if (!usage || !effective) return null;
  const limit = effective["image_generation.daily_limit"];
  const enabled = effective["image_generation.enabled"] && limit > 0 && usage.workspace_enabled;
  const heading = el("div", "panel-heading");
  heading.append(el("h2", "", "画图用量"), el("span", "badge " + (enabled ? "good" : "neutral"), enabled ? "已启用" : "已停用"));
  const body = el("div", "drawing-usage");
  const count = el("strong", "", usage.used + " / " + limit);
  const meter = el("progress");
  meter.max = Math.max(limit, 1);
  meter.value = Math.min(usage.used, meter.max);
  meter.setAttribute("aria-label", "当日画图额度用量");
  body.append(count, meter, el("p", "prompt-note", "UTC " + usage.utc_day + " · 全部会话共享"));
  if (!usage.workspace_enabled) body.append(el("p", "prompt-note", "启用工作区后才能保存生成的图片。"));
  const section = el("section", "card");
  section.append(heading, body);
  return section;
}

function renderDrawingCredentials() {
  const section = el("section", "card");
  const heading = el("div", "panel-heading");
  const google = draftValue("image_generation.provider") === "google_acp";
  heading.append(el("h2", "", google ? "Antigravity 认证" : "图像 API Key"));
  const body = el("div", "drawing-usage");
  if (google) body.append(el("p", "prompt-note", "与 Google ACP 聊天共用认证。"), googleCredentials());
  else body.append(imageCredentials());
  section.append(heading, body);
  return section;
}

function renderSettingsStatus() {
  const config = state.config;
  const status = el("section", "card");
  const header = el("div", "panel-heading");
  header.append(el("h2", "", "应用状态"), icon("info"));
  const body = el("div", "status-content");
  const list = el("dl");
  let stateLabel = ["已生效", "good"];
  if (!config.configured) stateLabel = ["磁盘配置无效", "danger"];
  else if (config.pending_restart) stateLabel = ["等待重启", "warn"];
  else if (config.pending_reload) stateLabel = ["等待加载", "warn"];
  for (const [label, value, css] of [
    ["运行状态", stateLabel[0], "badge " + stateLabel[1]],
    ["磁盘修订", config.revision.slice(0, 8), "mono"],
    ["生效修订", config.active_revision.slice(0, 8), "mono"],
    ["生效时区", config.timezone_effective || "—", ""],
  ]) {
    const row = el("div");
    const cell = el("dd");
    cell.append(el("span", css, value));
    row.append(el("dt", "", label), cell);
    list.append(row);
  }
  body.append(list);
  if (state.stale) {
    body.append(el("p", "", "磁盘上有新改动。合并后可以继续编辑并重新确认保存。"),
      button("加载磁盘并保留草稿", "secondary small", rebase));
  } else if (!config.configured) {
    body.append(el("p", "", "当前显示运行中的设置。修正磁盘配置后刷新。"));
  } else if (config.pending_restart) {
    body.append(el("p", "", "重启 chatd 后载入磁盘上的配置。"));
  } else if (!config.can_write) {
    body.append(el("p", "", "当前使用读令牌。可以在管理接口中切换令牌。"));
  }
  status.append(header, body);
  const side = $("settings-status");
  side.replaceChildren(status);
  if (state.group === "tools" && !state.stale && !$("settings-search").value) {
    const tips = el("section", "access-guide");
    const title = el("h2");
    title.append(icon("key"), document.createTextNode("权限怎么选"));
    tips.append(title, el("p", "", "多人共用时，建议把文件操作设为用户及以上，整理文件仅对管理员开放。"),
      el("p", "", "旧版适配器按访客处理。需要更高权限时，请先让适配器接入角色验证。"));
    side.append(tips);
  }
}

const promptSections = [
  ["common", "通用规则", [
    ["chat", "聊天基础", "每次聊天回合加载。"],
  ]],
  ["conversation", "会话场景", [
    ["direct", "私聊", "会话明确标记为私聊时加载。"],
    ["group", "群聊", "会话明确标记为群聊时加载。"],
    ["recent", "近期关注", "有可共享的近期话题或观察时加载。"],
    ["guidance", "平台语境", "当前适配器提供了场景说明时加载。"],
    ["schedule", "虚拟作息", "启用生活与日程时，所有聊天共享当前、上个和下个时段。"],
    ["own_activity", "近期个人活动", "私聊上下文包含近期本人活动时加载。"],
    ["interaction", "互动事件", "本轮包含结构化互动事件时加载。"],
  ]],
  ["step", "发送方式与工具阶段", [
    ["plain_reply", "私聊正文直发", "允许直接发送最终正文时加载。"],
    ["explicit_reply", "显式发送", "可以发送消息，且本轮需要调用发送工具时加载。"],
    ["send", "发送约定", "提供消息发送工具时加载。"],
    ["sticker", "使用表情", "平台支持表情并且本轮有可选收藏时加载。"],
    ["voice", "语音回复", "平台、服务、权限与本轮语音偏好允许合成时加载。"],
    ["fish_script", "Fish Audio 朗读稿", "仅在本轮可发语音且已知 Fish Audio 模型格式时加载。朗读标记只用于合成。"],
    ["fish_brackets", "语气和停顿", "s2-pro、s2.1-pro、s3-pro 和 drama-3 使用方括号。"],
    ["fish_scoped", "局部语气", "仅 s3-pro 和 drama-3 追加这段。"],
    ["fish_s1", "旧版语气和停顿", "仅 s1 使用圆括号。"],
    ["no_send", "发送不可用", "本轮没有提供消息发送工具时加载。"],
    ["watch", "等待事件", "提供事件关注工具时加载。"],
    ["discovery", "发现工具", "提供本地工具发现入口时加载。"],
    ["history", "当前会话历史", "历史查询工具可用或本轮已经调用时加载。"],
    ["global_memory", "跨会话记忆", "跨会话记忆搜索可用或本轮已经调用时加载。"],
    ["external", "外部内容", "涉及网页或文件工具时加载。"],
    ["files", "共享文件", "涉及工作区或附件保存时加载。"],
    ["attachment", "保存附件", "附件保存工具可用或本轮已经调用时加载。"],
    ["image", "视觉输入", "提供图文输入或涉及按需打开图片时加载。"],
    ["platform", "平台操作", "平台文档或调用工具可用或本轮已经调用时加载。"],
    ["continuation", "工具执行后", "本轮已经收到工具结果时加载。"],
  ]],
];

function renderPromptLayers() {
  const section = el("section", "card");
  const heading = el("div", "panel-heading");
  heading.append(el("h2", "", "提示词分层"), el("span", "badge", "只读"));
  const body = el("div", "prompt-layers");
  body.append(el("p", "prompt-note", "核心人格在上方编辑。Core 按会话和当前步骤加载下面适用的规则，未标记的会话使用通用规则。主动联系和记忆整理使用各自的任务提示。"));
  for (const [key, title, entries] of promptSections) {
    const group = el("details", "prompt-layer");
    group.append(el("summary", "", title));
    for (const [id, label, condition] of entries) {
      const text = state.config.prompt_layers?.[key]?.[id];
      if (!text) continue;
      const item = el("div", "prompt-rule");
      item.append(el("h3", "", label), el("p", "prompt-note", condition), el("pre", "memory-text", text));
      group.append(item);
    }
    body.append(group);
  }
  const platforms = el("details", "prompt-layer");
  platforms.append(el("summary", "", "平台场景说明"),
    el("p", "prompt-note", "由在线适配器在连接时提供。仅用于来源平台及账号的对应场景。"));
  if (!state.config.can_write) {
    platforms.append(el("p", "prompt-note", "使用写令牌连接后可查看平台说明原文。"));
  } else if (!state.config.adapter_guidance?.length) {
    platforms.append(el("p", "prompt-note", "当前在线适配器没有提供场景说明。"));
  } else {
    for (const adapter of state.config.adapter_guidance) {
      const item = el("div", "prompt-rule");
      item.append(el("h3", "", adapter.label));
      for (const [key, label] of [["common", "通用"], ["direct", "私聊"], ["group", "群聊"]]) {
        if (adapter[key]) item.append(el("p", "prompt-note", label), el("pre", "memory-text", adapter[key]));
      }
      platforms.append(item);
    }
  }
  body.append(platforms);
  section.append(heading, body);
  return section;
}

function renderConversationBlacklist() {
  const section = el("section", "card");
  const heading = el("div", "panel-heading");
  heading.append(el("h2", "", "会话黑名单"));
  const body = el("div", "prompt-layers");
  const note = el("p", "prompt-note", "勾选后立即停止处理该会话的新消息及待处理队列。已有记录仍可查看。取消勾选后从下一条新消息恢复。");
  const filter = el("input", "field-input");
  filter.type = "search";
  filter.placeholder = "筛选已加载的会话";
  filter.setAttribute("aria-label", filter.placeholder);
  const list = el("div", "block-list");
  const status = el("p", "prompt-note");
  status.setAttribute("role", "status");
  const rooms = new Map();
  let cursor = null;
  let loaded = false;
  const token = state.token;
  const more = button("加载已记录的会话", "secondary small", async () => {
    more.disabled = true;
    status.textContent = "正在加载会话…";
    try {
      const { data } = await request("/memory/scopes" + (cursor == null ? "" : "?cursor=" + cursor), { token });
      if (state.token !== token || !section.isConnected) return;
      for (const room of data.items) rooms.set(scopeKey(room), room);
      cursor = data.next_cursor;
      loaded = true;
      more.hidden = cursor == null;
      more.textContent = "加载更多会话";
      status.textContent = "";
      draw();
    } catch (error) {
      status.textContent = error.message;
    } finally {
      more.disabled = false;
    }
  });

  function draw() {
    const query = filter.value.trim().toLowerCase();
    const rows = [...rooms.values()].filter(room =>
      [room.platform, room.account, room.title, room.conversation].some(value => value?.toLowerCase().includes(query)));
    list.replaceChildren();
    for (const room of rows) {
      const row = el("label", "block-row");
      const checkbox = el("input");
      checkbox.type = "checkbox";
      checkbox.checked = room.blocked === true;
      checkbox.disabled = !state.config.can_write;
      const scope = {client_id: room.client_id, account: room.account, conversation: room.conversation};
      checkbox.addEventListener("change", async () => {
        checkbox.disabled = true;
        const blocked = checkbox.checked;
        try {
          const { data } = await request("/conversations/block", {method:"PUT", token, body:{scope, blocked}});
          room.blocked = data.blocked;
          status.textContent = room.blocked ? "已加入黑名单。" : "已移出黑名单。";
        } catch (error) {
          status.textContent = error.message;
        } finally {
          checkbox.checked = room.blocked === true;
          checkbox.disabled = !state.config?.can_write;
        }
      });
      const details = el("span");
      details.append(el("strong", "", room.title || room.conversation),
        el("small", "", [room.platform, room.account, room.conversation].join(" · ")));
      row.append(checkbox, details);
      list.append(row);
    }
    if (loaded && !rows.length) list.append(el("p", "prompt-note", "没有匹配的已加载会话。"));
    filter.hidden = !loaded;
  }

  filter.addEventListener("input", draw);
  draw();
  body.append(note, filter, list, more, status);
  section.append(heading, body);
  return section;
}

function renderToolStatus() {
  const { effective: active, tool_status: status } = state.config;
  const section = el("section", "card tool-status");
  const heading = el("div", "panel-heading");
  heading.append(el("h2", "", "运行中的工具"), el("span", "badge neutral", status.permissions === "roles" ? "逐项授权" : "兼容模式"));
  const grid = el("div", "tool-grid");
  const commands = status.commands || [];
  const files = status.workspace_enabled;
  const unlisted = key => status.permissions === "roles" && !active[toolRoles]?.[key] && "未授权";
  for (const [symbol, title, enabled, missing] of [
    ["search", "网页搜索", active["tools.web_search_enabled"], unlisted("web_search") || (!status.search_key_configured && "缺少密钥")],
    ["network", "阅读链接", active["tools.web_fetch_enabled"], unlisted("web_fetch")],
    ["stack", "共享工作区", files],
    ["terminal", "虚拟终端", active["tools.workspace_commands"], !files ? "需工作区" : !commands.length && "命令不可用"],
  ]) {
    const item = el("div", "tool-state");
    const badge = el("span", "tool-indicator " + (!enabled ? "" : missing ? "warn" : "good"));
    badge.append(el("span", "status-dot"), document.createTextNode(!enabled ? "已关闭" : missing || "已开启"));
    item.append(icon(symbol), el("strong", "", title), badge);
    grid.append(item);
  }
  const details = el("div", "tool-details");
  const running = files && active["tools.workspace_commands"];
  const minimum = (...keys) => roles[Math.max(...keys.map(key => roles.findIndex(([role]) => role === active["tools." + key])))][1];
  for (const [label, names, enabled, keys] of [
    ["只读", commands, running, ["workspace_min_role", "command_min_role"]],
    ["整理", status.organize_commands, running && active["tools.workspace_organize"], ["workspace_min_role", "command_min_role", "organize_min_role"]],
  ]) {
    if (!names?.length) continue;
    const row = el("div", "terminal-mode");
    const level = enabled ? minimum(...keys) : "未启用";
    row.append(el("strong", "", label), el("span", "badge " + (enabled ? "good" : "neutral"), level));
    details.append(row);
    for (const command of names) details.append(el("code", "", command));
  }
  const hint = status.permissions === "roles" ? "逐项授权会额外检查工具白名单和适配器的角色上限。" : "具体可用范围由角色和适配器能力决定。";
  details.append(el("p", "", hint));
  section.append(heading, grid, details);
  return section;
}

function renderSettings() {
  if (!state.config) return;
  const nav = groups.map((group) => {
    const tab = button(group.title, "", () => {
      state.group = group.id;
      $("settings-search").value = "";
      $("modified-only").checked = false;
      renderSettings();
      $("groups").querySelector('[aria-pressed="true"]')?.focus();
    });
    tab.prepend(icon(group.icon));
    tab.setAttribute("aria-pressed", String(state.group === group.id));
    return tab;
  });
  $("groups").replaceChildren(...nav);
  const search = $("settings-search").value.trim().toLowerCase();
  $("permission-view").setAttribute("aria-pressed", String(search === "权限"));
  const modifiedOnly = $("modified-only").checked;
  const configured = state.config.configured_paths || [];
  const contents = [];
  let accessList;
  for (const group of groups) {
    if (group.id !== state.group && !search && !modifiedOnly) continue;
    if (group.id === "attention" && !search && !modifiedOnly) contents.push(readingGuide());
    if (group.id === "tools" && !search && !modifiedOnly && state.config.tool_status) {
      contents.push(renderToolStatus());
    }
    for (const [title, paths] of group.sections) {
      const matches = paths.filter((path) => state.schema.has(path) && settingApplies(path)
        && (!modifiedOnly || configured.includes(path) || state.draft.has(path))
        && (!search || (search === "权限" ? path.includes("min_role") || path.startsWith("permissions.")
          : [path, group.title, title, ...getDescription(path), ...permissionKeywords(path)].join(" ").toLowerCase().includes(search))));
      if (!matches.length) continue;
      const section = el("section", "card");
      const heading = el("div", "panel-heading");
      heading.append(el("h2", "", title));
      section.append(heading, ...matches.map(renderField));
      if (search === "权限" && matches.includes(toolRoles)) accessList = section;
      else contents.push(section);
      if (matches.includes("persona.system_prompt") && state.config.prompt_layers && !modifiedOnly) {
        contents.push(renderPromptLayers());
      }
    }
    if (group.id === "attention" && !modifiedOnly
        && (!search || ["黑名单", "会话", "blacklist"].some(term => term.includes(search)))) {
      contents.push(renderConversationBlacklist());
    }
    if (group.id === "expression" && !search && !modifiedOnly && state.config.can_write) {
      contents.splice(1,0,expressionCard("凭据与试听", speechControls(true)));
      contents.push(expressionCard("表情收藏", stickerLibrary()));
    }
    if (group.id === "drawing" && !search && !modifiedOnly && state.schema.has("image_generation.enabled")) {
      const usage = renderDrawingStatus();
      if (usage) contents.push(usage);
      contents.push(renderDrawingCredentials());
    }
    if (group.id === "model" && search && !modifiedOnly && state.config.prompt_layers
        && !contents.some(section => section.querySelector(".prompt-layers"))
        && ["提示词", "场景", "私聊", "群聊", "平台场景说明", "prompt"].some(term => term.includes(search))) {
      contents.push(renderPromptLayers());
    }
  }
  if (accessList) contents.push(accessList);
  if (!contents.length) contents.push(el("div", "card timeline-empty", "没有符合条件的设置。"));
  $("settings-content").replaceChildren(...contents);
  renderSettingsStatus();
  updateSaveBar();
}

async function rebase() {
  const token = state.token;
  try {
    const response = await request("/config", { token });
    if (state.token !== token) return;
    applyConfig(response);
    state.baseEtag = state.etag;
    state.stale = false;
    setNotice("已加载磁盘配置。请检查保留的修改，再保存。", "warn");
    renderSettings();
  } catch (error) {
    setNotice(error.message, "danger");
  }
}

$("discard").addEventListener("click", () => {
  if (!state.config) return;
  state.draft.clear();
  state.invalid.clear();
  state.stale = false;
  state.baseEtag = state.etag;
  setNotice("");
  renderSettings();
});

async function waitForReload(revision, token) {
  for (let attempt = 0; attempt < 7; attempt++) {
    if (token !== state.token) return;
    const response = await request("/config", { token });
    if (token !== state.token) return;
    applyConfig(response);
    if (response.data.revision !== revision || response.data.pending_restart || !response.data.pending_reload) return;
    await new Promise((resolve) => setTimeout(resolve, 350));
  }
}

$("save").addEventListener("click", async () => {
  if ($("save").disabled) return;
  state.saving = true;
  const changes = Object.fromEntries([...state.draft].filter(([path]) => settingApplies(path)));
  const token = state.token;
  updateSaveBar();
  renderSettings();
  let saved = false;
  try {
    const { data } = await request("/config", { method: "PATCH", body: changes, etag: state.baseEtag });
    state.draft.clear();
    state.invalid.clear();
    saved = true;
    setNotice("配置已写入磁盘，正在确认运行状态。", "good");
    await waitForReload(data.revision, token);
    if (state.config.revision !== data.revision) {
      setNotice("配置已保存。磁盘随后又收到一份更新。", "warn");
    } else if (state.config.pending_restart) {
      setNotice("配置已保存，重启 chatd 后生效。", "warn");
    } else if (state.config.pending_reload) {
      setNotice("配置已保存，等待 chatd 加载。", "warn");
    } else {
      setNotice("配置已保存并生效。", "good");
    }
  } catch (error) {
    if (error.code === "stale_config") {
      state.stale = true;
      try { applyConfig(await request("/config")); } catch { state.stale = true; }
    }
    const field = error.field && getDescription(error.field)[0];
    const message = saved ? "配置已写入磁盘，暂时无法确认运行状态。" : error.message;
    setNotice((field ? field + " · " : "") + message, "danger");
  } finally {
    state.saving = false;
    if (state.view === "settings") renderSettings();
    updateSaveBar();
  }
});

function renderTurnList() {
  const list = state.turns.map((turn) => {
    const entry = button("", "turn-button", () => inspectTurn(turn.id));
    entry.className = "turn-button";
    entry.setAttribute("aria-pressed", String(turn.id === state.selectedTurn));
    entry.append(el("strong", "", turn.title || turn.conversation || "会话"), statusBadge(turn.outcome),
      el("small", "", [turn.platform, turn.account, routeLabel(turn)].filter(Boolean).join(" · ")),
      el("small", "", formatTime(turn.trigger_received_ms)));
    return entry;
  });
  if (!list.length) list.push(el("div", "timeline-empty", "还没有可查看的回合。"));
  $("turn-list").replaceChildren(...list);
  $("next-turns").hidden = state.nextTurn === null;
}

async function loadTurns(append = false, autoSelect = true) {
  const token = state.token;
  const version = ++state.listVersion;
  $("next-turns").disabled = true;
  if (!append) {
    $("turn-list").replaceChildren(el("div", "timeline-empty", "正在加载回合…"));
    $("turn-detail").replaceChildren(el("div", "timeline-empty", "选择一个回合查看详情。"));
  }
  try {
    const query = params({ limit: 20, ...state.turnFilters });
    if (append) query.set("cursor", state.nextTurn);
    const { data } = await request("/turns?" + query);
    if (version !== state.listVersion || state.view !== "turns" || state.token !== token || !state.config) return;
    state.turns = append ? [...state.turns, ...data.items] : data.items;
    state.nextTurn = data.next_cursor;
    renderTurnList();
    if (autoSelect && !append && data.items.length) {
      const selected = data.items.find((item) => item.id === state.selectedTurn);
      inspectTurn(selected?.id ?? data.items[0].id);
    }
  } catch (error) {
    if (state.view === "turns") setNotice(error.message, "danger");
  } finally {
    if (version === state.listVersion) $("next-turns").disabled = false;
  }
}

$("turn-filter").addEventListener("submit", (event) => {
  event.preventDefault();
  state.selectedTurn = null;
  state.detailVersion++;
  loadTurns();
});

$("event-jump").addEventListener("submit", (event) => {
  event.preventDefault();
  inspectIncoming($("event-id").value.trim());
});

async function inspectIncoming(id) {
  if (!/^[0-9]{1,19}$/.test(id)) return;
  const version = ++state.detailVersion;
  state.listVersion++;
  $("next-turns").disabled = false;
  const detail = $("turn-detail");
  detail.replaceChildren(el("p", "timeline-empty", "正在读取入站事件…"));
  try {
    const { data } = await request("/events/" + encodeURIComponent(id));
    if (state.view !== "turns" || version !== state.detailVersion || !state.config) return;
    if (data.turn_id !== null) {
      inspectTurn(data.turn_id);
      return;
    }
    state.selectedTurn = null;
    renderTurnList();
    const heading = el("div", "panel-heading");
    heading.append(el("h2", "", "入站事件 #" + data.seq), statusBadge(data.pending ? "pending" : "recorded"));
    const mode = data.delivery === "immediate" ? "即时处理" : data.delivery === "conversational" ? "自然对话" : "沿用适配规则";
    const background = data.hint === "background" && data.conversation_kind === "group";
    const reason = data.hint === "wake" ? "明确唤醒" : background ? "群聊后台" : data.conversation_kind === "direct" ? "私聊" : "互动";
    const waiting = data.pending ? "已入队，尚无完成的模型步骤。" : "已记录，当前不在处理队列。";
    const help = background ? deliveryHint("group","background") :
      data.pending && data.delivery === "immediate" ? "跳过合批，仍需等待可用模型与额度。" : "";
    detail.replaceChildren(heading, el("p", "turn-summary", reason+" · "+mode+" · "+formatTime(data.received_ms)),
      el("p", "timeline-empty",waiting+help));
    if (data.pending) detail.append(button("重新查询","secondary small",()=>inspectIncoming(id)));
  } catch (error) {
    if (version === state.detailVersion && state.view === "turns") detail.replaceChildren(el("p", "timeline-empty", error.message));
  }
}

async function inspectTurn(id) {
  const version = ++state.detailVersion;
  state.selectedTurn = id;
  renderTurnList();
  $("turn-detail").replaceChildren(el("div", "timeline-empty", "正在读取回合…"));
  try {
    const { data } = await request("/turns/" + encodeURIComponent(id));
    const actions = data.actions;
    if (state.view !== "turns" || version !== state.detailVersion || !state.config) return;
    const detail = $("turn-detail");
    const header = el("div", "panel-heading");
    header.append(el("h2", "", data.title || data.conversation || "回合详情"), statusBadge(data.continuing ? "waiting_for_actions" : data.outcome));
    const events = el("div", "timeline-row");
    events.append(el("strong", "", "回合 #" + id + " · 入站事件"), el("small", "mono", data.event_seqs.map((seq) => "#" + seq).join(" · ") || "—"),
      el("small", "", "输入 " + (data.input_tokens ?? "—") + " / 输出 " + (data.output_tokens ?? "—") + " tokens"));
    const scope = el("div", "timeline-row");
    scope.append(el("strong", "", "会话"), el("small", "", [data.platform, data.account, data.conversation].filter(Boolean).join(" / ") || "—"));
    if (data.reported_roles?.length) {
      const claims = [...new Set(data.reported_roles.map(role => roleLabels[role] || "未声明"))];
      scope.append(el("small", "", (data.client_id || "平台") + " 上报 · " + claims.join("、") + "（执行时再次核验）"));
    }
    const sends = actions.filter(action => action.tool === "message.send");
    const sent = sends.filter(action => action.status === "succeeded").length;
    const first = data.model_attempts?.[0];
    if (data.delivery) {
      const elapsed = first?.started_ms && data.trigger_received_ms ?
        " · 收到事件后 "+timeSpan(first.started_ms-data.trigger_received_ms)+" 开始请求模型" : "";
      scope.append(el("small","",routeLabel(data)+elapsed));
    }
    const lastAttempt = data.model_attempts?.at(-1);
    const summary = el("p", "turn-summary", [
      data.event_seqs.length > 1 ? "合批处理 " + data.event_seqs.length + " 条事件" : "",
      lastAttempt && lastAttempt.result !== "completed" ? outcomes[lastAttempt.result] || lastAttempt.result : "",
      sends.length ? "平台确认发出 " + sent + " / " + sends.length + " 条" : data.continuing ? "正在等待工具结果或下一步处理" : "这轮没有生成回复动作",
      sends.some(action => action.status === "in_flight") ? "仍在等待平台确认" : "",
      sends.some(action => action.status === "unknown") ? "有消息的送达状态未知" : "",
      sends.some(action => action.status === "superseded") ? "待发回复已被后续消息替代" : "",
    ].filter(Boolean).join(" · "));
    detail.replaceChildren(header, scope, summary);
    if (data.continuing || actions.some(a=>["pending","in_flight"].includes(a.status))) {
      detail.append(button("更新处理状态", "secondary small", () => inspectTurn(id)));
    }
    const technical = el("details", "technical-details");
    technical.append(el("summary", "", "技术详情"), events);
    for (const attempt of data.model_attempts || []) {
      const row = el("div", "timeline-row");
      row.append(el("strong", "", "模型请求 " + attempt.attempt), statusBadge(attempt.result),
        el("small", "", "步骤 " + (attempt.step + 1) + " · " + formatTime(attempt.ended_ms) + (attempt.started_ms ? " · 耗时 "+timeSpan(attempt.ended_ms-attempt.started_ms) : "")));
      technical.append(row);
    }
    const rows = new Map(actions.map((action) => [action.step + "/" + action.ordinal, action]));
    for (const tool of data.tools) {
      const action = rows.get(tool.step + "/" + tool.ordinal);
      const row = el("div", "timeline-row");
      row.append(el("code", "", tool.name), statusBadge(action?.status || tool.status),
        el("small", "", "步骤 " + (tool.step + 1) + (action ? " · 动作 #" + action.id : "")));
      if (action?.completed_ms) row.append(el("small", "", formatTime(action.completed_ms)));
      technical.append(row);
      rows.delete(tool.step + "/" + tool.ordinal);
    }
    for (const action of rows.values()) {
      const row = el("div", "timeline-row");
      row.append(el("code", "", action.tool), statusBadge(action.status), el("small", "mono", "#" + action.id));
      technical.append(row);
    }
    const raw = JSON.stringify(data, null, 2);
    const copyRow = el("div", "timeline-row");
    const copy = button("复制元数据", "secondary small", async () => {
      try {
        await navigator.clipboard.writeText(raw);
        setNotice("已复制回合元数据。", "good");
      } catch {
        setNotice("剪贴板不可用，可以从原始元数据中选中复制。", "warn");
      }
    });
    copy.prepend(icon("copy"));
    const rawToggle = button("查看 JSON", "secondary small", () => {
      pre.hidden = !pre.hidden;
      rawToggle.textContent = pre.hidden ? "查看 JSON" : "收起 JSON";
      rawToggle.setAttribute("aria-expanded", String(!pre.hidden));
    });
    rawToggle.setAttribute("aria-expanded", "false");
    const pre = el("pre", "metadata", raw);
    pre.hidden = true;
    copyRow.append(rawToggle, copy);
    technical.append(copyRow, pre);
    detail.append(technical);
  } catch (error) {
    if (state.view === "turns" && version === state.detailVersion) $("turn-detail").replaceChildren(el("div", "timeline-empty", error.message));
  }
}

$("refresh").addEventListener("click", async () => {
  if (state.refreshing || !state.config || state.saving) return;
  state.refreshing = true;
  updateConnection();
  try {
    setNotice("");
    if (state.view === "settings") {
      const token = state.token;
      const response = await request("/config", { token });
      if (state.token !== token) return;
      applyConfig(response);
      renderSettings();
    } else if (state.view === "chat") await chatPanel.refresh();
    else if (state.view === "life") await lifePanel.load();
    else if (state.view === "clients") await clientPanel.load();
    else if (state.view === "overview") await showOverview();
    else if (state.view === "turns") await loadTurns();
    else if (state.view === "logs") await showLogs();
    else if (leaveMemoryEditor()) await loadMemoryConsole(state.view, true);
  } catch (error) {
    setNotice(error.message, "danger");
  } finally {
    state.refreshing = false;
    updateConnection();
  }
});

$("next-turns").addEventListener("click", () => loadTurns(true));
for (const id of ["access-badge", "empty-connect", "connection-button"]) $(id).addEventListener("click", openConnect);
$("close-connect").addEventListener("click", () => $("connect-dialog").close());
$("connect-dialog").addEventListener("close", () => { $("token").value = ""; });
$("settings-search").addEventListener("input", renderSettings);
$("modified-only").addEventListener("change", renderSettings);
$("theme").addEventListener("click", () => {
  const dark = document.documentElement.dataset.theme !== "dark";
  document.documentElement.dataset.theme = dark ? "dark" : "light";
  try { localStorage.setItem("kira-theme",document.documentElement.dataset.theme); } catch {}
  $("theme").replaceChildren(icon(dark ? "sun" : "moon"));
  $("theme").setAttribute("aria-pressed", String(dark));
  window.dispatchEvent(new Event("console-theme"));
});
window.addEventListener("hashchange", () => {
  setNotice("");
  loadView();
});
window.addEventListener("beforeunload", (event) => {
  if (state.draft.size || memoryConsole.dirty) event.preventDefault();
});
document.addEventListener("keydown", (event) => {
  const editing = ["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName);
  if (event.key === "/" && !editing && !$("connect-dialog").open && state.config && state.view === "settings") {
    event.preventDefault();
    $("settings-search").focus();
  }
});
document.addEventListener("DOMContentLoaded", async () => {
  updateConnection();
  loadView();
  const saved = storedToken();
  if (saved) {
    try {
      await connect(saved, true);
      return;
    } catch (error) {
      if (error.code === "unauthorized") rememberToken("");
    }
  }
  openConnect();
});
