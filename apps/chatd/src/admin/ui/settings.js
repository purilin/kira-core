"use strict";

const groups = [
  { id: "model", title: "模型与人格", icon: "chip", sections: [
    ["模型", ["model.provider", "model.name", "model.acp_thinking_level", "model.acp_reuse_process", "model.max_output_tokens"]],
    ["看图与输入", ["model.input_modalities", "model.image_read_mode"]],
    ["核心人格", ["persona.system_prompt"]],
    ["采样", ["model.temperature", "model.top_p", "model.presence_penalty", "model.frequency_penalty"]],
  ] },
  { id: "tools", title: "工具与权限", icon: "key", sections: [
    ["工具状态", []],
    ["身份与授权", ["permissions.internal.mode", "permissions.internal.trusted_role_ceiling"]],
    ["后台任务", ["tools.background_tasks","tools.background_min_role"]],
    ["音频转写", ["tools.transcription_enabled","tools.transcription_url","tools.transcription_model","tools.transcription_daily_limit"]],
    ["MCP 服务", ["tools.mcp_url","tools.mcp_tools"]],
    ["网页访问", ["tools.web_search_enabled", "tools.web_fetch_enabled", "tools.web_browse", "tools.web_fetch_min_role"]],
    ["共享工作区", ["workspace.enabled", "tools.workspace_min_role", "tools.workspace_overwrite"]],
    ["虚拟终端", ["tools.workspace_commands", "tools.command_min_role", "tools.workspace_organize", "tools.organize_min_role"]],
    ["工具白名单", ["permissions.internal.min_role"]],
  ] },
  { id: "expression", title: "语音与表情", icon: "sound", sections: [
    ["语音回复", ["tts.enabled", "tts.provider", "tts.voice", "tts.automatic", "tts.min_role", "tts.daily_limit"]],
    ["密钥与试听", []],
    ["表情收藏", []],
    ["合成选项", ["tts.model", "tts.base_url", "tts.speed", "tts.timeout_secs"]],
  ]},
  { id: "drawing", title: "图像生成", icon: "spark", sections: [
    ["画图工具", ["image_generation.enabled", "image_generation.provider", "image_generation.daily_limit", "image_generation.min_role"]],
    ["画图凭据", []],
    ["供应商设置", ["image_generation.agy_model", "image_generation.model", "image_generation.base_url", "image_generation.timeout_secs"]],
  ] },
  { id: "attention", title: "回复与注意力", icon: "clock", sections: [
    ["回复节奏", ["attention.legacy_message_delivery", "attention.pace_replies", "attention.direct_quiet_ms", "attention.group_quiet_ms", "attention.max_batch_wait_ms", "attention.background_check_interval_secs"]],
    ["群聊注意力", ["attention.group_observation_calls_per_day", "attention.group_sleep_minutes", "attention.wake_keywords"]],
    ["会话黑名单", []],
    ["回合限制", ["turn.parallel_conversations", "turn.max_model_calls", "turn.max_tool_calls", "turn.max_visible_tools"]],
    ["主动联系", ["social_contact.relationship_mode","social_contact.pace", "social_contact.quiet_start_hour", "social_contact.quiet_end_hour"]],
  ] },
  { id: "memory", title: "记忆与预算", icon: "stack", sections: [
    ["记忆", ["memory.cross_conversation_search", "memory.semantic_calls_per_day", "turn.history_items", "turn.history_bytes"]],
    ["每日额度", ["budget.total_cloud_calls_per_day", "budget.proactive_cloud_calls_per_day"]],
  ] },
  { id: "runtime", title: "运行", icon: "terminal", sections: [
    ["运行设置", ["timezone", "server.write_action_timeout_secs", "logging.level"]],
  ] },
];

// Both search boxes and the category tabs share this index. Never index stored values.
const extras = {
  "核心人格": ["提示词分层 私聊 群聊 场景 平台规则 prompt", ()=>state.config.prompt_layers && renderPromptLayers()],
  "工具状态": ["可用工具 工具没权限 为什么不能调用", ()=>state.config.tool_status && renderToolStatus()],
  "密钥与试听": ["语音 语音密钥 鱼声 fishaudio fish audio tts api key apikey 试听 凭据", ()=>state.config.can_write && expressionCard("凭据与试听",speechControls(true))],
  "表情收藏": ["表情包 收藏 图片 sticker 收藏夹", ()=>state.config.can_write && expressionCard("表情收藏",stickerLibrary())],
  "画图凭据": ["画图密钥 绘图 认证 图像 api key apikey agy 登录", ()=>state.schema.has("image_generation.enabled") && renderDrawingCredentials()],
  "画图工具": ["画图额度 今日用量 绘图 画图次数", renderDrawingStatus],
  "会话黑名单": ["屏蔽 禁止 群聊 私聊 忽略 blacklist", renderConversationBlacklist],
  "回复节奏": ["即时模式 桌宠 消息合批 如何读消息", readingGuide],
};
const settingAliases = {
  "model.provider":"模型切换 Google 登录 授权 认证 agy gemini acp api key apikey",
  "model.acp_thinking_level":"推理强度 思考深度",
  "model.image_read_mode":"图片 多模态 识图 视觉 image",
  "persona.system_prompt":"人设 性格 角色 核心提示词 system prompt",
  "attention.wake_keywords":"关键词唤醒 唤醒词 关键字",
  "attention.group_observation_calls_per_day":"巡群 群聊额度 潜水 关闭巡检",
  "attention.pace_replies":"秒回 打字间隔 回复延迟",
  "social_contact.pace":"主动聊天 主动联系频率 主动问候冷却 挂念",
  "social_contact.relationship_mode":"主动问候 主动聊天 熟人 主动模式",
  "budget.proactive_cloud_calls_per_day":"私聊 主动消息 主动联系额度",
  "memory.cross_conversation_search":"跨平台 换号 记忆检索 经历 回忆 memory_search",
  "permissions.internal.min_role":"权限 用户权限 白名单 访客 管理员",
  "permissions.internal.trusted_role_ceiling":"权限上限 信任平台",
  "tts.provider":"fishaudio fish audio 鱼声",
  "tts.min_role":"语音权限",
  "image_generation.min_role":"绘图权限 画图权限 图片权限",
  "tools.web_browse":"主动上网 浏览器 网页搜索 访问网页",
  "tools.workspace_commands":"跑命令 执行命令 shell",
};
const settingsLinks = [
  {id:"library",title:"共享工作区",symbol:"folder",keywords:"笔记 收藏 目录 工作区 Markdown 归档 预览 文档 文件"},
  {id:"life",title:"生活与日程",symbol:"clock",keywords:"日程 作息 睡眠 自主规划 生活 经历 时间线 挂念 兴趣 任务 研究 订阅 RSS 足迹"},
  {id:"clients",title:"平台接入与配置",symbol:"key",keywords:"平台配置 接入 密钥 适配器 token 令牌"},
  {id:"memories",title:"记忆库",symbol:"stack",keywords:"画像 记忆库 编辑记忆 关系"},
];
function settingMatches(query, value) {
  const haystack = value.toLowerCase();
  const compact = haystack.replace(/\s+/g,"");
  return query.split(/\s+/).every(word=>haystack.includes(word) || compact.includes(word));
}
function settingIndex() {
  const entries = [];
  for (const group of groups) {
    for (const [section,paths] of group.sections) {
      const base = {id:"settings",group:group.id,section,symbol:group.icon,description:group.title+" · "+section};
      for (const path of paths) {
        if (!state.schema.has(path) || !settingApplies(path)) continue;
        const [title,detail] = getDescription(path);
        const keywords = [group.title,section,path,title,detail,settingAliases[path],...permissionKeywords(path)].join(" ");
        entries.push({...base,title,path,keywords});
      }
      if (!extras[section] || (!state.config.can_write && ["表情收藏","密钥与试听"].includes(section))) continue;
      const title = {"核心人格":"提示词分层","画图工具":"画图用量","回复节奏":"如何读消息"}[section] || section;
      entries.push({...base,title,keywords:[group.title,section,title,extras[section][0]].join(" ")});
    }
  }
  return entries;
}
function resetSettingsNavigation() {
  state.section = state.focusPath = null;
  $("settings-search").value = "";
  $("modified-only").checked = false;
  $("subgroups").replaceChildren();
}
function openSettings(group,section,path) {
  resetSettingsNavigation();
  state.group = group;
  state.section = section;
  state.focusPath = path;
  if (state.view !== "settings") location.hash = "settings";
  else renderSettings();
}
function settingsTabs(active, sections, filtering) {
  const tabs = groups.map(group=>{
    const tab = button(group.title,"",()=>{
      openSettings(group.id);
      $("groups").querySelector('[aria-pressed="true"]')?.focus({preventScroll:true});
    });
    tab.prepend(icon(group.icon));
    tab.setAttribute("aria-pressed",String(!filtering && group.id===active.id));
    return tab;
  });
  $("groups").replaceChildren(...tabs);
  const sub = $("subgroups");
  sub.replaceChildren();
  if (filtering) return;
  for (const title of sections) {
    const tab = button(title,"",()=>{
      openSettings(active.id,title);
      $("subgroups").querySelector('[aria-pressed="true"]')?.focus({preventScroll:true});
    });
    tab.setAttribute("aria-pressed",String(title===state.section));
    sub.append(tab);
  }
}
function renderSettings() {
  if (!state.config) return;
  const search = $("settings-search").value.trim().toLowerCase();
  const modified = $("modified-only").checked;
  const filtering = Boolean(search || modified);
  const configured = new Set(state.config.configured_paths);
  $("permission-view").setAttribute("aria-pressed",String(search==="权限"));
  const index = settingIndex();
  const active = groups.find(g=>g.id===state.group) || groups[0];
  const sections = [...new Set(index.filter(e=>e.group===active.id).map(e=>e.section))];
  if (!sections.includes(state.section)) state.section=sections[0];
  settingsTabs(active,sections,filtering);
  const matches = index.filter(e=>{
    if (!filtering) return e.group===active.id && e.section===state.section;
    if (modified && (!e.path || !(configured.has(e.path) || state.draft.has(e.path)))) return false;
    if (search==="权限") return e.path?.includes("min_role") || e.path?.startsWith("permissions.");
    return settingMatches(search,e.keywords);
  });
  const contents = [];
  const routes = search && !modified ? settingsLinks.filter(link=>settingMatches(search,link.keywords)) : [];
  if (filtering) {
    const summary = el("div","settings-results");
    summary.append(el("span","", "找到 "+(matches.length+routes.length)+" 项"),button("清除筛选","secondary small",()=>openSettings(active.id,state.section)));
    $("subgroups").append(summary);
    for (const link of routes) {
      const route = el("a","settings-route");
      route.href="#"+link.id;
      route.append(icon(link.symbol),link.title,icon("arrow"));
      contents.push(route);
    }
  }
  for (const group of groups) {
    for (const [title] of group.sections) {
      const items=matches.filter(e=>e.group===group.id && e.section===title);
      if (!items.length) continue;
      const fields=items.filter(e=>e.path);
      if (fields.length) {
        const card=el("section","card");
        const heading=el("div","panel-heading");
        heading.append(el("h2","",title));
        if (filtering) heading.append(button(group.title+" →","secondary small",()=>openSettings(group.id,title,fields[0].path)));
        if (title==="主动联系" && !filtering) heading.append(button("每日额度 "+draftValue("budget.proactive_cloud_calls_per_day")+" →","secondary small",()=>openSettings("memory","每日额度","budget.proactive_cloud_calls_per_day")));
        card.append(heading,...fields.map(e=>renderField(e.path)));
        contents.push(card);
      }
      if (items.some(e=>!e.path)) {
        const extra=extras[title][1]();
        if (extra) contents.push(extra);
      }
    }
  }
  if (!contents.length) {
    const empty=el("div","card timeline-empty","没有匹配项。部分参数仅在选择对应的服务商后显示。");
    empty.append(button("查看模型设置","secondary small",()=>openSettings("model")));
    contents.push(empty);
  }
  $("settings-content").replaceChildren(...contents);
  renderSettingsStatus();
  updateSaveBar();
  const shortcuts=el("section","card settings-shortcuts");
  const head=el("div","panel-heading");
  head.append(el("h2","","常用入口"));
  shortcuts.append(head);
  for (const [label,path] of [["核心人格","persona.system_prompt"],["群聊唤醒","attention.wake_keywords"],["主动问候","social_contact.relationship_mode"],["工具白名单",toolRoles],["每日额度","budget.total_cloud_calls_per_day"],["跨会话记忆","memory.cross_conversation_search"]]) {
    const entry=index.find(e=>e.path===path);
    if (!entry) continue;
    const link=button(label,"",()=>openSettings(entry.group,entry.section,path));
    link.append(icon("arrow"));
    shortcuts.append(link);
  }
  $("settings-status").append(shortcuts);
  if (state.focusPath) {
    const field=[...$("settings-content").querySelectorAll("[data-path]")].find(row=>row.dataset.path===state.focusPath);
    state.focusPath=null;
    field?.classList.add("setting-target");
    field?.scrollIntoView({block:"center"});
    field?.querySelector("input,select,textarea,button")?.focus({preventScroll:true});
  }
}
