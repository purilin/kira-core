"use strict";

const toolRoles = "permissions.internal.min_role";
const ceilings = "permissions.internal.trusted_role_ceiling";
const roleLabels = {guest:"访客", user:"用户", admin:"管理员"};
const adminOnlyTools = new Set(["mcp_list","mcp_call","runtime_status","workspace.overwrite","workspace.shared_write"]);
const localTools = new Map([
  ["web_search","网页搜索"], ["web_download","下载网页文件"], ["history_search","聊天记录"], ["image_open","查看图片"],
  ["attention_watch","等待新消息"], ["attention_focus","临时关注"], ["memory_manage","管理记忆"],
  ["contact_preference","联系偏好"], ["contact_relationship","主动联系"], ["contact_remember","记录联系线索"],
  ["schedule_read","查看日程"], ["schedule_plan","调整日程 · 仅私聊"], ["activity_change","切换活动 · 仅私聊"],
  ["audio_transcribe","音频转写"], ["mcp_list","MCP 工具说明 · 仅管理员私聊"], ["mcp_call","MCP 只读调用 · 仅管理员私聊"],
  ["intent_read","后台任务与挂念 · 仅私聊"], ["intent_manage","安排任务 · 仅私聊"],
  ["runtime_status","运行状态 · 仅管理员"],
  ["workspace.document","读取文档"], ["workspace.image","图片另存"],
  ["workspace.list","列出文件"], ["workspace.read","读取文件"], ["workspace.search","搜索文件"],
  ["workspace.write","写入文件"], ["workspace.edit","编辑笔记文件"], ["workspace.mkdir","创建目录"], ["workspace.move","移动或重命名文件"], ["workspace.archive","归档清理文件"], ["workspace.overwrite","覆盖文件 · 仅管理员"], ["workspace.shared_write","写入共享区 shared/ · 仅管理员私聊"],
  ["workspace.save_attachment","保存附件"], ["workspace.save_sticker","收藏工作区表情"], ["workspace.upload","上传文件"]
]);
function inheritedToolRole(policy, id) {
  if (!policy || !id) return null;
  const match = id.match(/^([^._]+)[._]/);
  if (match) {
    if (Object.hasOwn(policy, match[1] + ".*")) return policy[match[1] + ".*"];
    if (Object.hasOwn(policy, match[1] + "_*")) return policy[match[1] + "_*"];
  }
  if (Object.hasOwn(policy, "*")) return policy["*"];
  return null;
}
function effectiveToolRole(policy, id) {
  if (!policy || !id) return null;
  if (Object.hasOwn(policy, id)) return policy[id];
  return inheritedToolRole(policy, id);
}
function permissionKeywords(path) {
  if (path === toolRoles) return [...localTools].flat().concat(["通配符","批量","预设","日常推荐"]);
  if (path === ceilings) return ["适配器","平台角色","身份上限"];
  if (path === "image_generation.min_role") return ["image_generate","白名单"];
  return [];
}
$("permission-view").addEventListener("click", () => {
  $("settings-search").value = $("settings-search").value === "权限" ? "" : "权限";
  $("modified-only").checked = false;
  renderSettings();
});

function setPermissions(path, next) {
  updateDraft(path, next);
  const expanded = [...document.querySelectorAll(".tool-family[open]")].map(node=>node.dataset.family);
  renderSettings();
  for (const group of document.querySelectorAll(".tool-family")) {
    if (expanded.includes(group.dataset.family)) group.open=true;
  }
}

function setPermission(path, key, value) {
  const next = {...draftValue(path)};
  if (value) next[key] = value;
  else delete next[key];
  setPermissions(path, next);
}

function permissionHints(info, path, readOnly) {
  const strict = draftValue("permissions.internal.mode") === "roles";
  const policy = draftValue(toolRoles) || {};
  const hint = text => info.append(el("p","permission-warn",text));
  const legacy = state.config.tool_status?.legacy_drawing_rule;
  if (path === "image_generation.min_role" && legacy) {
    if (state.draft.has(path)) {
      hint("保存后将只使用这里的绘图权限。");
    } else {
      const merge = button("保留当前门槛并清理旧项","reset", () => {
        if (!state.draft.size) state.baseEtag = state.etag;
        state.draft.set(path, draftValue(path));
        renderSettings();
      });
      merge.disabled = readOnly;
      info.append(merge);
    }
    if (!state.draft.has(path)) hint("检测到旧绘图规则 · " + roleLabels[legacy] + (strict ? "。已按更严格的门槛显示。" : "。兼容模式下未启用。")
      + "修改此项并保存会清理旧规则。");
  }
  if (!strict) return;
  function showPermission(key) {
    openSettings("access","工具白名单");
    const target=[...$("settings-content").querySelectorAll("select[data-key]")].find(row=>row.dataset.key===key);
    if (target) {
      target.closest("details").open=true;
      target.scrollIntoView({block:"center"});
      target.focus({preventScroll:true});
    }
  }
  if (path==="image_generation.min_role") {
    const imageRole=effectiveToolRole(policy,"image_open");
    const higher=imageRole && Object.keys(roleLabels).indexOf(imageRole)>Object.keys(roleLabels).indexOf(draftValue(path));
    if (!imageRole || higher) {
      const warning=el("p","permission-warn",higher ? "聊天参考图需要「查看图片」权限，当前最低角色为"+roleLabels[imageRole]+"。" : "聊天图片暂不能用作参考图，需放行「查看图片」。");
      warning.append(button("查看权限 →","guide-link",()=>showPermission("image_open")));
      info.append(warning);
    }
  }
  const required={
    "tools.web_search_enabled":["web_search"],
    "tools.transcription_enabled":["audio_transcribe"],
    "tools.mcp_tools":["mcp_list","mcp_call"],
    "tools.background_tasks":["intent_read","intent_manage"],
    "image_generation.min_role":["workspace.read","workspace.upload"]
  };
  const missing=required[path]?.filter(id=>!effectiveToolRole(policy,id));
  if (missing?.length) {
    const warning=el("p","permission-warn", (path==="image_generation.min_role" ? "图片发回聊天还缺权限" : "工具白名单还未放行")+" · "+missing.map(id=>localTools.get(id).split(" · ")[0]).join("、"));
    warning.append(button("去授权 →","guide-link",()=>showPermission(missing[0])));
    info.append(warning);
  }
  if (path === "tools.web_fetch_min_role") {
    const inherited = !Object.hasOwn(policy,"web_fetch") && inheritedToolRole(policy,"web_fetch");
    const row = el("label","permission-grant");
    const enabled = el("input");
    enabled.type = "checkbox";
    enabled.checked = Boolean(effectiveToolRole(policy,"web_fetch"));
    enabled.disabled = readOnly || Boolean(inherited);
    enabled.onchange = () => setPermission(toolRoles,"web_fetch",enabled.checked ? draftValue(path) : null);
    row.append(enabled,document.createTextNode("允许使用网页阅读工具"));
    info.append(row);
    if (inherited) hint("当前由通配符规则（web.*、web_* 或 *）授权，如需关闭请调整对应通配符。");
    else if (!enabled.checked) hint("未授权，开启阅读开关后仍不可用。");
  }
  if (["image_generation.min_role","tts.min_role","tools.web_fetch_min_role"].includes(path)) {
    info.append(el("p","","平台信任上限未设置时，所有人按访客处理。"));
  }
}

function toolFamily(id) {
  if (id.startsWith("workspace.")) return "工作区与文件";
  if (/^(schedule_|activity_|intent_)/.test(id)) return "日程与后台任务";
  if (/^(contact_|attention_|history_|memory_)/.test(id)) return "对话、记忆与联系";
  if (localTools.has(id)) return "联网、媒体与服务";
  return "自定义工具与通配符";
}

function permissionMap(path, title, detail, readOnly) {
  const platforms = path === ceilings;
  const strict = draftValue("permissions.internal.mode") === "roles";
  const values = draftValue(path) || {};
  const adapters = new Map((state.config.tool_status?.adapters || []).map(a => [a.id,a]));
  const entries = platforms ? new Map([...adapters].map(([id,a])=>[id,a.label || id])) : new Map(localTools);
  const reserved = new Set(["web_fetch","image_generate"]);
  for (const key of Object.keys(values)) {
    if (!entries.has(key) && (platforms || !reserved.has(key))) entries.set(key,key);
  }
  const panel = el("div","permission-panel");
  panel.dataset.path = path;
  const head = el("div","permission-heading");
  head.append(el("strong","",title),el("span","badge "+(strict?"good":"neutral"),
    state.draft.has(path) ? "修改待保存" : strict ? "逐项授权" : "兼容模式下不生效"));
  panel.append(head,el("p","",detail));
  if (platforms) panel.append(el("p","", "未设置上限的适配器最多按访客处理。账号级 ID 可跨群识别同一个人，权限由适配器单独上报和复核。"));
  if (!platforms && !strict) return panel;
  if (!platforms) {
    panel.append(el("p","", "支持通配符分组规则（如 workspace.*、web.*、web_* 或 *），精确工具名优先于分组通配符和全局通配符。"));
    if (!readOnly) {
      const presets = el("div","permission-presets");
      const baseMap = () => {
        const next = {};
        if (Object.hasOwn(values,"web_fetch")) next.web_fetch = values.web_fetch;
        return next;
      };
      presets.append(
        button("日常推荐","secondary small",() => {
          const next = baseMap();
          for (const id of localTools.keys()) next[id] = adminOnlyTools.has(id) ? "admin" : "user";
          setPermissions(path, next);
        }),
        button("全部仅管理员","secondary small",() => {
          const next = baseMap();
          for (const id of localTools.keys()) next[id] = "admin";
          setPermissions(path, next);
        }),
        button("全部清空","reset",() => {
          setPermissions(path, baseMap());
        }),
        el("span","preset-hint","一键套用（会替换当前工具白名单与通配符），不影响独立管理的绘图与网页阅读开关")
      );
      panel.append(presets);
    }
  }
  const grids = new Map();
  const familyKeys = new Map();
  for (const [id, name] of entries) {
    const family=platforms ? "平台" : toolFamily(id);
    if (!grids.has(family)) {
      grids.set(family,el("div","permission-grid"));
      familyKeys.set(family,[]);
    }
    familyKeys.get(family).push(id);
    const grid=grids.get(family);
    const row = el("label","permission-item");
    const text = el("span");
    text.append(el("strong","",name));
    if (id !== name) text.append(el("small","mono",id));
    if (platforms) {
      const a = adapters.get(id);
      text.append(el("small","",a ? (a.actor_scope === "account" ? "账号级 ID" : "会话级 ID") + " · "
        + (a.roles ? "上报角色" : "未上报角色") : "当前离线"));
    }
    const control = el("select","field-input");
    control.setAttribute("aria-label",name + " · " + title);
    control.dataset.key = id;
    const inherited = !platforms && !id.includes("*") ? inheritedToolRole(values, id) : null;
    const fallbackLabel = platforms ? "默认 · 访客" : inherited ? "继承 · " + roleLabels[inherited] : "未授权";
    control.add(new Option(fallbackLabel,""));
    for (const [role, label] of roles) control.add(new Option(platforms ? roleLabels[role] : label,role));
    control.disabled = readOnly || !strict;
    control.value = Object.hasOwn(values,id) ? values[id] : "";
    control.onchange = () => {
      setPermission(path,id,control.value);
      [...document.querySelectorAll(".permission-item select")].find(item =>
        item.dataset.key === id && item.closest(".permission-panel").dataset.path === path)?.focus();
    };
    row.append(text,control);
    grid.append(row);
  }
  for (const [family,grid] of grids) {
    if (platforms) {
      panel.append(grid);
      continue;
    }
    const box=el("details","tool-family");
    box.dataset.family=family;
    const query=$("settings-search").value.trim().toLowerCase();
    let count=0;
    for (const row of grid.children) {
      const id=row.querySelector("select").dataset.key;
      const effective = id.includes("*") ? values[id] : effectiveToolRole(values, id);
      if (effective) count++;
      const changed=values[id]!==state.config.configured?.[path]?.[id];
      if ((query && query!=="权限" && settingMatches(query,id+" "+(localTools.get(id) || ""))) || (state.review && changed)) {
        box.open=true;
        row.classList.add("matching-tool");
      }
    }
    const summary=el("summary","",family);
    summary.append(el("span","family-meta",count+" / "+grid.childElementCount+" 已授权"));
    if (!readOnly && family !== "自定义工具与通配符") {
      const batch = el("select","field-input family-batch");
      batch.setAttribute("aria-label","批量设置 · " + family);
      batch.add(new Option("批量设置…",""));
      for (const [role, label] of roles) batch.add(new Option("全组 · " + label, role));
      batch.add(new Option("全组取消授权","clear"));
      batch.addEventListener("click", event => event.stopPropagation());
      batch.addEventListener("change", event => {
        event.stopPropagation();
        const choice = batch.value;
        if (!choice) return;
        const next = {...values};
        for (const id of familyKeys.get(family) || []) {
          if (reserved.has(id)) continue;
          if (choice === "clear") delete next[id];
          else next[id] = adminOnlyTools.has(id) ? "admin" : choice;
        }
        setPermissions(path, next);
        [...document.querySelectorAll(".tool-family")].find(node => node.dataset.family === family)?.querySelector("select.family-batch")?.focus();
      });
      summary.append(batch);
    }
    box.append(summary,grid);
    panel.append(box);
  }
  if (strict && !readOnly) {
    const add = el("form","permission-add");
    const id = el("input","field-input");
    id.placeholder = platforms ? "离线适配器 client_id" : "自定义工具 ID 或通配符（如 workspace.*、web_*、*）";
    id.setAttribute("aria-label",id.placeholder);
    id.maxLength = 256;
    id.required = true;
    const select = el("select","field-input");
    select.setAttribute("aria-label", platforms ? "新平台上限" : "新工具权限");
    for (const [role,label] of roles) select.add(new Option(platforms ? roleLabels[role] : label,role));
    if (!platforms) select.value = "admin";
    const submit = el("button","button secondary","添加");
    id.oninput = () => id.setCustomValidity("");
    add.onsubmit = event => {
      event.preventDefault();
      const key = id.value.trim();
      if (!key || entries.has(key) || (!platforms && reserved.has(key))) {
        id.setCustomValidity("请填写新 ID。已有条目及绘图、网页阅读请直接修改对应设置。");
        return id.reportValidity();
      }
      if (!platforms && key.includes("*") && key !== "*" && !/^[^._*]+[._]\*$/.test(key)) {
        id.setCustomValidity("通配符仅支持 * 或单段前缀（如 workspace.*、web_*）。");
        return id.reportValidity();
      }
      setPermission(path,key,select.value);
    };
    add.append(id,select,submit);
    panel.append(add);
  }
  return panel;
}
