"use strict";

// Reference the same paths as the editor, never duplicate controls or persist secrets here.
function settingsHome(index) {
  const home = el("section","settings-home");
  const v = draftValue;
  const active = path=>v(path) ? "开启" : "关闭";
  const ms = path=>v("attention."+path)/1000+" 秒";
  const symbols={"tools.web_search_enabled":"search","persona.system_prompt":"bubble","attention.wake_keywords":"wave","social_contact.relationship_mode":"send","permissions.internal.mode":"key"};
  const tasks = el("div","setting-tasks");
  for (const [title,path,description] of [
    ["接入聊天模型","model.name",v("model.name") || "尚未选模型 · 只接收事件"],
    ["调整人格与语气","persona.system_prompt",isNonDefault("persona.system_prompt") ? "自定义人格" : "使用默认人格"],
    ["调整回复等待","attention.direct_quiet_ms","私聊 "+ms("direct_quiet_ms")+" · 群聊 "+ms("group_quiet_ms")],
    ["设置群聊唤醒","attention.wake_keywords",(v("attention.wake_keywords")?.length || 0)+" 个唤醒词 · "+(v("budget.proactive_cloud_calls_per_day") && v("attention.group_observation_calls_per_day") ? "巡检上限 "+v("attention.group_observation_calls_per_day")+" 次" : "巡检暂停")],
    ["让她主动联系","social_contact.relationship_mode",v("budget.proactive_cloud_calls_per_day") ? "主动额度 "+v("budget.proactive_cloud_calls_per_day")+" 次 / 天" : "主动额度为 0 · 已暂停"],
    ["限制每日用量","budget.total_cloud_calls_per_day","模型调用上限 "+v("budget.total_cloud_calls_per_day")+" 次"],
    ["网页搜索与密钥","tools.web_search_enabled",!state.config.tool_status?.search_key_configured ? "Brave · 缺少密钥" : "已配置密钥 · 搜索"+active("tools.web_search_enabled")],
    ["语音与试听","tts.enabled","语音回复 · "+active("tts.enabled")],
    ["画图与密钥","image_generation.enabled","图像生成 · "+active("image_generation.enabled")],
    ["管理工具权限","permissions.internal.mode",v("permissions.internal.mode")==="roles" ? "逐项授权" : "兼容模式"],
  ]) {
    const item = index.find(e=>e.path===path);
    if (!item) continue;
    const tile = button("","setting-task",()=>openSettings(item.group,item.section));
    const copy = el("span");
    copy.append(el("strong","",title),el("small","",state.schema.get(path).redacted ? "查看设置" : description));
    tile.append(icon(symbols[path] || item.symbol),copy,icon("arrow"));
    tasks.append(tile);
  }
  home.append(el("h2","",state.draft.size ? "常用设置 · 含未保存的修改" : "常用设置"),tasks);
  const links = el("div","setting-links");
  for (const link of settingsLinks) {
    const a=el("a","",link.title);
    a.prepend(icon(link.symbol));
    a.href="#"+link.id;
    links.append(a);
  }
  home.append(el("h2","","相关页面"),links);
  return home;
}

// Mirror cross-field invariants enforced by Config. A disabled feature is only a hint.
function settingConflicts(value) {
  const errors=new Map();
  const total=value("budget.total_cloud_calls_per_day");
  if (typeof total === "number") {
    for (const path of ["budget.proactive_cloud_calls_per_day","memory.semantic_calls_per_day"]) {
      const n=value(path);
      if (typeof n === "number" && n>total) errors.set(path,"不能超过每日调用总额度（"+total+" 次）。");
    }
  }
  for (const [key,max] of [["attention.wait_minutes",60],["attention.max_checks",10]]) {
    const n=value(key);
    if (n!=null && (!Number.isInteger(n) || n<1 || n>max)) errors.set(key,"请输入 1 到 "+max+" 之间的整数。");
  }
  const max=value("attention.max_batch_wait_ms");
  const direct=value("attention.direct_quiet_ms");
  const group=value("attention.group_quiet_ms");
  if (typeof max === "number" && typeof direct === "number" && typeof group === "number") {
    const required=Math.max(direct,group);
    if (required>max) errors.set("attention.max_batch_wait_ms","最长等待至少需 "+required+" 毫秒，或缩短私聊、群聊等待。");
  }
  return errors;
}

function settingAdvice(section,v) {
  const proactive="budget.proactive_cloud_calls_per_day";
  const files="workspace.enabled";
  const strict=v("permissions.internal.mode")==="roles";
  const budget=v(proactive);
  const observation=v("attention.group_observation_calls_per_day");
  switch(section) {
    case "模型": return usesGoogleAcp()
      ? ["Google 账号和 Gemini 密钥任选一种。已配置时直接选择模型即可。"]
      : ["密钥只绑定当前接口。自定义接口地址仍在服务器 config.toml 的 model.base_url 中设置。"];
    case "看图与输入": return [v("model.input_modalities")?.includes("image")
      ? "平台也要支持提供图片，模型才能读取原图。" : "当前只传文字。要读取原图，请先选择「文本和图片」。"];
    case "回复风格": return ["建议先只调随机性，观察几轮再改其他项。留空沿用服务商默认值，部分模型不接受自定义采样参数。"];
    case "私聊延续": return [!v("attention.continuation_enabled") ? "私聊延续已关闭。" : !budget ? "主动额度为 0，私聊延续暂停。先设置每日主动额度。" : "等待不消耗额度，每次检查消耗 1 次主动额度。遵守主动联系的勿扰时段。","每日额度",proactive];
    case "回复节奏": return ["自然对话会等你说完再处理，模型生成时间另计。即时交互跳过等待和模拟打字。","即时模式","attention.legacy_message_delivery"];
    case "群聊注意力": return [!observation ? "已关闭主动巡检。被提及、唤醒或互动时仍可参考同群近期消息。"
      : !budget ? "主动额度为 0，群聊不会主动巡检。" : "巡检与私聊问候共用每天 "+budget+" 次主动额度。群聊上限可设得更低，给私聊留余量。","每日额度",proactive];
    case "主动联系": {
      const hours={adaptive:2,frequent:1,quiet:6}[v("social_contact.pace")];
      return [budget ? "同一话题沉默后，等 "+hours+" 小时再考虑，连续沉默也不延长。有新消息或新挂念时可提前。每次评估消耗 1 次主动额度，每天共享 "+budget+" 次。"
        : "主动额度为 0，当前不会主动问候。先分配额度，再选择联系人和安静时段。","每日额度",proactive];
    }
    case "每日额度": return ["按 UTC 零点重置。一次聊天可能多次调用模型。主动调用和记忆整理都计入总额度，语音、画图各自计数。","记忆整理","memory.semantic_calls_per_day"];
    case "记忆与整理": return ["近期聊天直接进入上下文。空闲整理另外调用模型，受每日总额度限制。","每日额度","budget.total_cloud_calls_per_day"];
    case "对话上下文": return ["条数和字节数同时限制本轮带入的聊天历史。先碰到哪一项就停止增加，不会删除已存记录。"];
    case "后台任务": return [budget>1 ? "在「生活与日程」管理任务。网址任务还需要阅读链接和自主浏览。" : "后台模型任务会保留最后一次主动调用，额度至少设为 2。","每日额度",proactive];
    case "网页访问": return [v("tools.web_search_enabled") && !state.config.tool_status?.search_key_configured
      ? "搜索尚未就绪。只阅读指定网页时可直接使用「阅读链接」，无需搜索密钥。"
      : !v("tools.web_search_enabled") && state.config.tool_status?.search_key_configured ? "已配置搜索密钥。打开「搜索公开网页」并保存配置后才能使用。"
      : v("tools.web_browse") && !v("tools.web_fetch_enabled") ? "自主浏览需要同时开启「阅读链接」。" : "查资料用搜索，打开网址用阅读链接。只想读你发的网页时，保持自主浏览关闭。",...(strict ? ["工具白名单",toolRoles] : [])];
    case "音频转写": case "画图工具":
      if (!v(files)) return ["当前工作区已关闭。启用并重启 chatd 后才可使用。","共享工作区",files];
      if (section==="画图工具") return ["先选择供应商并保存，再设置模型和凭据。每日上限为 0 时暂停。","模型与密钥",v("image_generation.provider")==="google_acp"?"image_generation.agy_model":"image_generation.model"];
      return ["先保存转写地址，再单独保存该地址的密钥。仅管理员私聊可用。"];
    case "MCP 服务": return ["先保存服务地址，再单独保存该地址的密钥。只有名单内的只读工具可用。"];
    case "语音回复": return [v("tts.provider")==="elevenlabs" && !v("tts.voice") ? "ElevenLabs 需要填写音色 ID。保存后在本页下方设置密钥并试听。" : "选好服务与音色后先保存配置，再在本页下方保存密钥并试听。","模型与语速","tts.model"];
    case "合成选项": return ["调整模型或地址后，先保存，再回到语音回复页试听。","语音回复","tts.enabled"];
    case "工具白名单": return [strict ? "展开分类调整授权。网页阅读、绘图与语音请在对应功能中设置。" : "兼容模式不检查白名单。若要逐项授权，先切换模式并核对平台信任上限。","授权模式","permissions.internal.mode"];
    case "身份与授权": return strict ? ["平台上报角色会受信任上限约束。新平台默认最多按访客处理。","工具白名单",toolRoles] : ["兼容模式沿用各功能自己的角色要求。切换到逐项授权后，请检查平台上限和工具白名单。"];
    case "回合限制": return ["低配设备可先降低并行会话数。模型或工具调用次数过低，可能导致查完资料却无法继续作答。"];
    default: return [];
  }
}

function refreshSettingGuide() {
  const guide=$("settings-content").querySelector(".setting-guide");
  if (!guide) return;
  const [message,label,path]=settingAdvice(guide.dataset.section,draftValue);
  guide.hidden=!message;
  if (!message || (guide.dataset.message===message && guide.dataset.path===(path || ""))) return;
  guide.dataset.message=message;
  guide.dataset.path=path || "";
  guide.replaceChildren(el("p","",message));
  if (label) guide.append(button(label+" →","guide-link",()=>openSettings(null,null,path)));
}
