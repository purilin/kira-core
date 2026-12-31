"use strict";

const groups = [
  { id:"home", title:"常用设置", icon:"grid", sections:[] },
  { id: "model", title: "模型与人格", icon: "chip", sections: [
    ["模型", ["model.provider", "model.name", "model.acp_thinking_level", "model.acp_reuse_process", "model.max_output_tokens"]],
    ["看图与输入", ["model.input_modalities", "model.image_read_mode"]],
    ["核心人格", ["persona.system_prompt", "persona.prompts_file"]],
    ["回复风格", ["model.temperature", "model.top_p", "model.presence_penalty", "model.frequency_penalty"]],
  ] },
  { id: "attention", title: "回复与注意力", icon: "clock", sections: [
    ["回复节奏", ["attention.direct_quiet_ms", "attention.group_quiet_ms", "attention.max_batch_wait_ms", "attention.pace_replies"]],
    ["私聊延续", ["attention.continuation_enabled","attention.wait_minutes","attention.max_checks"]],
    ["即时与合批", ["attention.legacy_message_delivery"]],
    ["群聊注意力", ["attention.wake_keywords", "attention.group_observation_calls_per_day", "attention.group_sleep_minutes"]],
    ["会话黑名单", []],
    ["主动联系", ["social_contact.relationship_mode","social_contact.pace", "social_contact.quiet_start_hour", "social_contact.quiet_end_hour"]],
  ] },
  { id: "tools", title: "工具与服务", icon: "terminal", sections: [
    ["工具状态", []],
    ["后台任务", ["tools.background_tasks","tools.background_min_role"]],
    ["音频转写", ["tools.transcription_enabled","tools.transcription_url","tools.transcription_model","tools.transcription_daily_limit"]],
    ["MCP 服务", ["tools.mcp_url","tools.mcp_tools"]],
    ["网页访问", ["tools.web_search_enabled", "tools.web_fetch_enabled", "tools.web_browse", "tools.web_fetch_min_role", "tools.web_download_max_mb", "tools.web_download_ttl_hours", "tools.web_download_allowed_extensions"]],
    ["共享工作区", ["workspace.enabled", "tools.workspace_min_role", "tools.workspace_overwrite"]],
  ] },
  { id:"access", title:"身份与权限", icon:"user", sections:[
    ["身份与授权", ["permissions.internal.mode", "permissions.internal.trusted_role_ceiling"]],
    ["工具白名单", ["permissions.internal.min_role"]],
  ] },
  { id: "expression", title: "语音与表情", icon: "sound", sections: [
    ["语音回复", ["tts.enabled", "tts.provider", "tts.voice", "tts.automatic", "tts.min_role", "tts.daily_limit"]],
    ["表情收藏", []],
    ["合成选项", ["tts.model", "tts.base_url", "tts.speed", "tts.timeout_secs"]],
  ]},
  { id: "drawing", title: "图像生成", icon: "spark", sections: [
    ["画图工具", ["image_generation.enabled", "image_generation.provider", "image_generation.daily_limit", "image_generation.min_role"]],
    ["画图模型与密钥", ["image_generation.agy_model", "image_generation.model", "image_generation.base_url", "image_generation.timeout_secs"]],
  ] },
  { id: "memory", title: "记忆与预算", icon: "stack", sections: [
    ["记忆与整理", ["memory.cross_conversation_search", "memory.semantic_calls_per_day"]],
    ["对话上下文", ["turn.history_items", "turn.history_bytes"]],
    ["每日额度", ["budget.total_cloud_calls_per_day", "budget.proactive_cloud_calls_per_day", "attention.background_check_interval_secs"]],
  ] },
  { id: "runtime", title: "系统运行", icon: "sliders", sections: [
    ["运行设置", ["timezone", "server.write_action_timeout_secs", "logging.level"]],
    ["回合限制", ["turn.parallel_conversations", "turn.max_model_calls", "turn.max_tool_calls", "turn.max_visible_tools"]],
  ] },
];

// Both search boxes and the category tabs share this index. Never index stored values.
const extras = {
  "核心人格": ["提示词分层 私聊 群聊 场景 平台规则 prompt", ()=>state.config.prompt_layers && renderPromptLayers()],
  "工具状态": ["可用工具 工具没权限 为什么不能调用", ()=>state.config.tool_status && renderToolStatus()],
  "语音回复": ["语音 语音密钥 鱼声 fishaudio fish audio tts api key apikey 试听 凭据", ()=>state.config.can_write && expressionCard("凭据与试听",speechControls(true))],
  "表情收藏": ["表情包 收藏 图片 sticker 收藏夹", ()=>state.config.can_write && expressionCard("表情收藏",stickerLibrary())],
  "画图模型与密钥": ["画图密钥 绘图 认证 图像 api key apikey agy 登录", ()=>state.schema.has("image_generation.enabled") && renderDrawingCredentials()],
  "画图工具": ["画图额度 今日用量 绘图 画图次数", renderDrawingStatus],
  "会话黑名单": ["屏蔽 禁止 群聊 私聊 忽略 blacklist", renderConversationBlacklist],
  "即时与合批": ["即时模式 桌宠 消息合批 如何读消息", readingGuide],
};
const settingAliases = {
  "model.temperature":"随机性 温度 口语化 采样",
  "model.top_p":"核采样",
  "attention.background_check_interval_secs":"群聊巡检间隔 私聊主动检查",
  "attention.direct_quiet_ms":"合批 连发 等待 延迟",
  "attention.legacy_message_delivery":"桌宠 即时模式",
  "turn.history_items":"聊天历史 记得几条",
  "tools.web_search_enabled":"联网 搜索引擎 Brave 密钥 网页搜索密钥 搜索 API Key apikey BRAVE_SEARCH_API_KEY",
  "tools.web_fetch_enabled":"网址 URL 访问链接",
  "model.provider":"模型切换 Google 登录 授权 认证 agy gemini acp api key apikey OpenAI 聊天密钥 模型密钥 OPENAI_API_KEY",
  "model.frequency_penalty":"frequency penalty 重复惩罚",
  "model.presence_penalty":"presence penalty",
  "model.acp_thinking_level":"推理强度 思考深度",
  "model.image_read_mode":"图片 多模态 识图 视觉 image",
  "persona.system_prompt":"人设 性格 角色 核心提示词 system prompt",
  "persona.prompts_file":"外部提示词 提示词文件 热重载 prompts toml json",
  "attention.wake_keywords":"关键词唤醒 唤醒词 关键字",
  "attention.group_observation_calls_per_day":"巡群 群聊额度 潜水 关闭巡检",
  "attention.continuation_enabled":"一问一答 私聊延续 追问 没回复 后续",
  "attention.wait_minutes":"再等多久 无回复 超时",
  "attention.max_checks":"等待次数 回看次数 上限",
  "attention.pace_replies":"秒回 打字间隔 回复延迟",
  "social_contact.pace":"主动聊天 主动联系频率 主动问候冷却 挂念",
  "social_contact.relationship_mode":"主动问候 主动聊天 熟人 主动模式",
  "budget.proactive_cloud_calls_per_day":"私聊 主动消息 主动联系额度",
  "memory.cross_conversation_search":"跨平台 换号 记忆检索 经历 回忆 memory_search",
  "permissions.internal.min_role":"权限 用户权限 白名单 访客 管理员",
  "permissions.internal.trusted_role_ceiling":"权限上限 信任平台",
  "tts.provider":"语音服务 fishaudio fish audio 鱼声",
  "tts.min_role":"语音权限",
  "image_generation.enabled":"文生图 图生图 参考图 改图 重绘 image edit img2img",
  "image_generation.min_role":"绘图权限 画图权限 图片权限",
  "tools.web_browse":"主动上网 浏览器 网页搜索 访问网页",
  "tools.web_download_max_mb":"下载大小 单文件上限 MB GB web_download",
  "tools.web_download_ttl_hours":"下载清理 过期时间 TTL 自动删除 download",
  "tools.web_download_allowed_extensions":"下载白名单 后缀 扩展名 文件类型 extension",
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
      if (!extras[section] || (!state.config.can_write && ["表情收藏","语音回复"].includes(section))) continue;
      const title = {"语音回复":"密钥与试听","画图模型与密钥":"画图凭据","核心人格":"提示词分层","画图工具":"画图用量","即时与合批":"如何读消息"}[section] || section;
      entries.push({...base,title,keywords:[group.title,section,title,extras[section][0]].join(" ")});
    }
  }
  return entries;
}
function resetSettingsNavigation() {
  state.review = false;
  state.section = state.returnSection = state.focusPath = state.focusExtra = null;
  $("settings-search").value = "";
  $("modified-only").checked = false;
  $("subgroups").replaceChildren();
}
function openSettings(group,section,path,focusExtra=false) {
  resetSettingsNavigation();
  const target = path && settingIndex().find(item=>item.path===path);
  state.group = target?.group || group;
  state.section = target?.section || section;
  state.focusPath = path;
  state.focusExtra = focusExtra;
  if (state.view !== "settings") location.hash = "settings";
  else {
    renderSettings();
    if (!path && !focusExtra) window.scrollTo(0,0);
  }
}
function settingsTabs(active, index, filtering) {
  const sub = $("subgroups");
  const nav = $("groups");
  const picker = $("settings-picker");
  const selected = (tab,yes) => tab.setAttribute("aria-pressed",String(yes));
  const offset = nav.scrollTop;
  sub.replaceChildren();
  nav.replaceChildren();
  picker.replaceChildren();
  if (filtering) picker.add(new Option("筛选结果 · 跳转到设置…","",true,true));
  for (const group of groups) {
    const current = !filtering && group.id===active.id;
    const entries = index.filter(e=>e.group===group.id);
    const tab = button(group.title,"setting-category",()=>{
      openSettings(group.id);
      nav.querySelector('.setting-category[aria-pressed=true]')?.focus({preventScroll:true});
    });
    tab.prepend(icon(group.icon));
    selected(tab,current);
    nav.append(tab);
    if (group.id==="home") {
      picker.add(new Option(group.title,group.id,false,current));
      continue;
    }
    const options = el("optgroup");
    options.label=group.title;
    for (const title of new Set(entries.map(e=>e.section))) {
      const chosen = current && title===state.section;
      options.append(new Option(group.title+" · "+title,group.id+"/"+title,false,chosen));
      if (!current) continue;
      const child = button(title,"",()=>{
        openSettings(group.id,title);
        sub.querySelector('[aria-pressed=true]')?.focus({preventScroll:true});
      });
      selected(child,chosen);
      sub.append(child);
    }
    picker.append(options);
    if (current) nav.append(sub);
  }
  if (!sub.isConnected) nav.append(sub);
  nav.scrollTop=offset;
  const target=nav.querySelector("#subgroups [aria-pressed=true]") || nav.querySelector(".setting-category[aria-pressed=true]");
  if (target && target.offsetTop<nav.scrollTop) nav.scrollTop=target.offsetTop-8;
  if (target && target.offsetTop+target.offsetHeight>nav.scrollTop+nav.clientHeight)
    nav.scrollTop=target.offsetTop+target.offsetHeight-nav.clientHeight+8;
}
$("settings-picker").onchange = event=>{
  if (event.target.value) openSettings(...event.target.value.split("/"));
};
$("save-summary").onclick = ()=>{
  if (state.review) return openSettings(state.group,state.returnSection ?? state.section);
  const savedSection = state.section;
  resetSettingsNavigation();
  state.returnSection = savedSection;
  state.review=true;
  renderSettings();
  window.scrollTo(0,0);
};
function isNonDefault(path) {
  return path && !state.schema.get(path)?.redacted &&
    (state.invalid.has(path) || !valuesEqual(draftValue(path),defaultValue(path)));
}
function renderSettings() {
  if (!state.config) return;
  const search = $("settings-search").value.trim().toLowerCase();
  const modified = $("modified-only").checked;
  if (search || modified || !state.draft.size) state.review=false;
  const filtering = Boolean(search || modified || state.review);
  $("permission-view").setAttribute("aria-pressed",String(search==="权限"));
  const index = settingIndex();
  const active = groups.find(g=>g.id===state.group) || groups[0];
  const sections = [...new Set(index.filter(e=>e.group===active.id).map(e=>e.section))];
  if (!sections.includes(state.section)) state.section=sections[0];
  settingsTabs(active,index,filtering);
  const matches = index.filter(e=>{
    if (!filtering) return e.group===active.id && e.section===state.section;
    if (state.review) return state.draft.has(e.path);
    if (modified && !isNonDefault(e.path)) return false;
    if (search==="权限") return e.path?.includes("min_role") || e.path?.startsWith("permissions.");
    return settingMatches(search,e.keywords);
  });
  const contents = !filtering && active.id==="home" ? [settingsHome(index)] : [];
  const routes = search && !modified ? settingsLinks.filter(link=>settingMatches(search,link.keywords)) : [];
  if (filtering) {
    const summary = el("div","settings-results");
    summary.append(el("strong","",state.review ? "待保存的修改" : "找到 "+(matches.length+routes.length)+" 项"),
      button(state.review ? "返回编辑" : "清除筛选","secondary small",()=>openSettings(active.id,state.review ? (state.returnSection ?? state.section) : state.section)));
    contents.push(summary);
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
        if (fields.some(e=>state.schema.get(e.path)?.type!=="object")) {
          const details = button("参数与默认值","technical-toggle",()=>{
            const open=card.classList.toggle("show-parameters");
            details.setAttribute("aria-pressed",String(open));
          });
          details.setAttribute("aria-pressed","false");
          heading.append(details);
        }
        if (filtering) heading.append(button(group.title+" →","secondary small",()=>openSettings(group.id,title,fields[0].path)));
        card.append(heading);
        if (!filtering) {
          const guide=el("div","setting-guide");
          guide.dataset.section=title;
          card.append(guide);
        }
        card.append(...fields.map(e=>renderField(e.path)));
        contents.push(card);
      }
      const special = items.find(e=>!e.path);
      if (filtering && special && matches.length>1) {
        contents.push(button(group.title+" · "+special.title+" →","settings-route",()=>openSettings(group.id,title,null,true)));
      } else if (special) {
        const extra=extras[title][1]();
        if (extra) {
          extra.dataset.extra=title;
          contents.push(extra);
        }
      }
    }
  }
  if (!contents.length || (filtering && !matches.length && !routes.length)) {
    const empty=el("div","card timeline-empty","没有符合条件的设置。部分参数仅在选择对应的服务商后显示。");
    empty.append(button("返回常用设置","secondary small",()=>openSettings("home")));
    contents.push(empty);
  }
  closeGoogleLogin?.();
  $("settings-content").replaceChildren(...contents);
  renderSettingsStatus();
  updateSaveBar();
  if (state.focusExtra) {
    state.focusExtra=false;
    const extra=$("settings-content").querySelector("[data-extra]");
    if (extra) {
      extra.tabIndex=-1;
      extra.scrollIntoView({block:"center"});
      extra.focus({preventScroll:true});
    }
  }
  if (state.focusPath) {
    const field=[...$("settings-content").querySelectorAll("[data-path]")].find(row=>row.dataset.path===state.focusPath);
    state.focusPath=null;
    field?.classList.add("setting-target");
    field?.scrollIntoView({block:"center"});
    field?.querySelector(".field-control input,.field-control select,textarea,.permission-item select")?.focus({preventScroll:true});
  }
}
