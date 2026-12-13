"use strict";

const toolRoles = "permissions.internal.min_role";
const ceilings = "permissions.internal.trusted_role_ceiling";
const roleLabels = {guest:"访客", user:"用户", admin:"管理员"};
const localTools = new Map([
  ["web_search","网页搜索"], ["history_search","聊天记录"], ["image_open","查看图片"],
  ["attention_watch","等待新消息"], ["attention_focus","临时关注"], ["memory_manage","管理记忆"],
  ["contact_preference","联系偏好"], ["contact_relationship","主动联系"], ["contact_remember","记录联系线索"],
  ["schedule_read","查看日程"], ["schedule_plan","调整日程 · 仅私聊"], ["activity_change","切换活动 · 仅私聊"],
  ["audio_transcribe","音频转写 · 仅管理员私聊"], ["mcp_list","MCP 工具说明 · 仅管理员私聊"], ["mcp_call","MCP 只读调用 · 仅管理员私聊"],
  ["intent_read","后台任务与挂念 · 仅私聊"], ["intent_manage","安排任务 · 仅私聊"],
  ["runtime_status","运行状态 · 仅管理员私聊"],
  ["workspace.document","读取文档"], ["workspace.image","图片另存"],
  ["workspace.list","列出文件"], ["workspace.read","读取文件"], ["workspace.search","搜索文件"],
  ["workspace.write","写入文件"], ["workspace.mkdir","创建目录"], ["workspace.overwrite","覆盖文件 · 仅管理员"],
  ["workspace.save_attachment","保存附件"], ["workspace.upload","上传文件"],
  ["workspace.exec","只读命令 · 仅私聊"], ["workspace.organize","整理文件 · 仅私聊"]
]);
function permissionKeywords(path) {
  if (path === toolRoles) return [...localTools].flat();
  if (path === ceilings) return Object.keys(draftValue(path) || {});
  if (path === "image_generation.min_role") return ["image_generate","白名单"];
  return [];
}
$("permission-view").addEventListener("click", () => {
  $("settings-search").value = $("settings-search").value === "权限" ? "" : "权限";
  $("modified-only").checked = false;
  renderSettings();
});

function setPermission(path, key, value) {
  const next = {...draftValue(path)};
  if (value) next[key] = value;
  else delete next[key];
  updateDraft(path, next);
  renderSettings();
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
  if (path === "tools.web_fetch_min_role") {
    const row = el("label","permission-grant");
    const enabled = el("input");
    enabled.type = "checkbox";
    enabled.checked = Boolean(policy.web_fetch);
    enabled.disabled = readOnly;
    enabled.onchange = () => setPermission(toolRoles,"web_fetch",enabled.checked ? draftValue(path) : null);
    row.append(enabled,document.createTextNode("允许使用网页阅读工具"));
    info.append(row);
    if (!enabled.checked) hint("未授权，开启阅读开关后仍不可用。");
  }
  if (path === "tools.web_search_enabled" && !policy.web_search) hint("工具白名单尚未授权网页搜索。");
  if (path === "image_generation.min_role" && (!policy["workspace.upload"] || !policy["workspace.read"])) {
    hint("工作区读取或上传未授权。生成后可能无法发回聊天。");
  }
  if (["image_generation.min_role","tts.min_role","tools.web_fetch_min_role"].includes(path)) {
    info.append(el("p","","平台信任上限未设置时，所有人按访客处理。"));
  }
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
  const grid = el("div","permission-grid");
  for (const [id, name] of entries) {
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
    control.add(new Option(platforms ? "默认 · 访客" : "未授权",""));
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
  if (entries.size) panel.append(grid);
  if (strict && !readOnly) {
    const add = el("form","permission-add");
    const id = el("input","field-input");
    id.placeholder = platforms ? "离线适配器 client_id" : "自定义工具 ID";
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
      setPermission(path,key,select.value);
    };
    add.append(id,select,submit);
    panel.append(add);
  }
  return panel;
}
