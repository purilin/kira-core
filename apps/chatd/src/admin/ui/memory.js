"use strict";

const memoryConsole = {
  scopes: null,
  scopesNext: null,
  version: 0,
  dirty: false,
  saving: false,
  cleanupGraph: null,
  pendingEpisode: null,
  memories: newMemoryPage(),
  relationships: { filters: {}, selected: null, focus: null, items: [] },
};

const memoryGroups = [
  ["自我与偏好", {persona:"核心人格",label:"主题标签目录"}],
  ["人物与关系", { familiar:"熟人档案",profile:"对话习惯",personal_interest:"个人兴趣",guidance:"常驻提示",identity:"跨平台身份绑定",relationship:"关系记录",contact_preference:"联系偏好"}],
  ["经历与对话", {history:"入站消息与附件",sent:"已确认发出的消息",summary:"会话滚动摘要",episode:"情景回忆",shared_episode:"共享情景"}],
  ["近况与意图", {recent:"跨会话近期观察",follow_up:"待跟进事项",contact_thought:"主动联系备注"}],
  ["知识与收藏", {fact:"长期事实",shared_interest:"共享兴趣来源"}],
];

const memoryKinds = Object.assign({}, ...memoryGroups.map(([, kinds]) => kinds));
const memoryStates = {
  active: "有效", eligible: "可供召回", replaced: "旧版本", disabled: "已停用", inactive: "已失效",
  expired: "已过期", open: "待跟进", claimed: "处理中", complete: "已完成", consumed: "已使用",
  muted: "已停联", snoozed: "暂缓联系",
};
const metadataLabels = {
  event_kind: "事件类型", expires_ms: "到期时间", ended_ms: "结束时间", revision: "内容版本",
  due_ms: "跟进时间", snooze_until_ms: "暂缓至", audience: "模型可见范围", supersedes: "上一版本",
  through_seq: "摘要截至事件", label: "主题标签", aliases: "别名", shareable: "允许共享",
  episode_id: "来源情景", person_id: "关联身份", person_key: "联系标识", invited: "来自主动邀请",
  ended_seq: "结束事件", claimed_seq: "跟进事件", interval_multiplier: "联系间隔倍率",
};
const partLabels = { image: "图片", file: "文件", attachment: "附件", audio: "音频", mention: "提及", reply: "引用" };
const profileTopics = { "dialogue.address": "称呼", "dialogue.tone": "语气", "dialogue.length": "回复篇幅", "dialogue.format": "回复格式" };

function memoryTitle(item) {
  const topic = item.kind === "profile" ? profileTopics[item.topic] || item.topic : item.topic;
  return topic || item.actor || memoryKinds[item.kind];
}

function newMemoryPage() {
  return { kind: "episode", filters: {}, selected: null, items: [], next: null, counts: {}, expanded: new Set(["经历与对话"]) };
}

function resetMemoryConsole() {
  memoryConsole.version++;
  memoryConsole.scopes = null;
  memoryConsole.scopesNext = null;
  memoryConsole.dirty = false;
  memoryConsole.saving = false;
  memoryConsole.pendingEpisode = null;
  memoryConsole.memories = newMemoryPage();
  memoryConsole.relationships = { filters: {}, selected: null, focus: null, items: [] };
  memoryConsole.cleanupGraph?.();
  $("memories-view").replaceChildren();
  $("relationships-view").replaceChildren();
}

function leaveMemoryEditor() {
  if (memoryConsole.saving) return false;
  if (memoryConsole.dirty && !window.confirm("丢弃这条记录的未保存编辑？")) return false;
  memoryConsole.dirty = false;
  return true;
}

function scopeLabel(item) {
  return [item.platform, item.account, item.conversation].filter(Boolean).join(" / ");
}

function labeledControl(label, input) {
  const field = el("label", "editor-field");
  field.append(el("span", "", label), input);
  return field;
}

function editorInput(value = "", { area = false, maxLength, placeholder, type } = {}) {
  const input = el(area ? "textarea" : "input", "field-input");
  input.value = value;
  if (maxLength) input.maxLength = maxLength;
  if (placeholder) input.placeholder = placeholder;
  if (type) input.type = type;
  return input;
}

function appendOption(input, value, label) {
  const option = el("option", "", label);
  option.value = value;
  input.append(option);
}

function scopeFilters(view) {
  const page = memoryConsole[view];
  const form = el("form", "filter-bar");
  form.setAttribute("role", "search");
  form.setAttribute("aria-label", view === "memories" ? "筛选记忆" : "筛选关系");
  const platform = el("select", "field-input");
  platform.setAttribute("aria-label", "平台");
  const conversation = el("select", "field-input");
  conversation.setAttribute("aria-label", "账号与会话");
  const query = editorInput(page.filters.query || "", { type: "search", maxLength: 80,
    placeholder: view === "memories" ? "搜索标题或内容…" : "搜索人物或关系…" });
  query.setAttribute("aria-label", "关键词");
  function choosePlatforms(selected) {
    platform.replaceChildren();
    appendOption(platform, "", "所有平台");
    const clients = new Map((memoryConsole.scopes || []).map((entry) => [entry.client_id, entry.platform]));
    if (selected && !clients.has(selected)) clients.set(selected, selected);
    for (const [id, name] of clients) appendOption(platform, id, name);
    platform.value = selected;
  }
  choosePlatforms(page.filters.platform || "");
  const chooseRooms = (selected = "") => {
    conversation.replaceChildren();
    appendOption(conversation, "", "所有会话");
    const entries = (memoryConsole.scopes || []).filter((entry) => !platform.value || platform.value === entry.client_id);
    for (const entry of entries) {
      appendOption(conversation, JSON.stringify([entry.client_id, entry.account, entry.conversation]),
        (platform.value ? [entry.account, entry.conversation] : [entry.platform, entry.account, entry.conversation]).join(" / "));
    }
    conversation.value = selected;
    if (selected && conversation.selectedIndex < 0) {
      appendOption(conversation, selected, JSON.parse(selected).slice(1).join(" / "));
      conversation.value = selected;
    }
  };
  chooseRooms(page.filters.conversation ? JSON.stringify([
    page.filters.platform, page.filters.account, page.filters.conversation,
  ]) : "");
  platform.addEventListener("change", () => chooseRooms());
  const submit = el("button", "button secondary", "筛选");
  submit.type = "submit";
  submit.prepend(icon("search"));
  form.append(platform, conversation);
  const actor = editorInput(page.filters.actor || "", { type: "search", maxLength: 80, placeholder: "发言人 ID" });
  actor.setAttribute("aria-label", "发言人 ID");
  const archived = el("input");
  archived.type = "checkbox";
  archived.checked = page.filters.archived === true;
  if (view === "memories") form.append(actor);
  form.append(query);
  if (view === "memories") {
    const label = el("label", "check");
    label.append(archived, el("span", "", "包含已归档"));
    form.append(label);
  }
  form.append(submit);
  if (memoryConsole.scopesNext != null) {
    const more = button("更多会话", "secondary small", async () => {
      const version = memoryConsole.version;
      more.disabled = true;
      try {
        const { data } = await request("/memory/scopes?cursor=" + memoryConsole.scopesNext);
        if (version !== memoryConsole.version || !form.isConnected) return;
        memoryConsole.scopes.push(...data.items);
        memoryConsole.scopesNext = data.next_cursor;
        choosePlatforms(platform.value);
        chooseRooms(conversation.value);
        more.hidden = memoryConsole.scopesNext == null;
      } catch (error) {
        setNotice(error.message, "danger");
      } finally {
        more.disabled = false;
      }
    });
    form.append(more);
  }
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (!leaveMemoryEditor()) return;
    const room = conversation.value ? JSON.parse(conversation.value) : null;
    page.filters = {};
    if (platform.value) page.filters.platform = platform.value;
    if (room) [page.filters.platform, page.filters.account, page.filters.conversation] = room;
    if (query.value.trim()) page.filters.query = query.value.trim();
    if (view === "memories") {
      if (actor.value.trim()) page.filters.actor = actor.value.trim();
      if (archived.checked) page.filters.archived = true;
    }
    page.selected = null;
    page.focus = null;
    loadMemoryConsole(view);
  });
  return form;
}

async function loadMemoryConsole(view, refresh = false) {
  if (!state.config) return;
  const version = ++memoryConsole.version;
  const token = state.token;
  const current = () => state.view === view && token === state.token && version === memoryConsole.version;
  const root = $(view + "-view");
  const page = memoryConsole[view];
  root.replaceChildren(el("div", "card timeline-empty", "正在读取记录…"));
  memoryConsole.cleanupGraph?.();
  try {
    const isLibrary = view === "memories";
    const filters = new URLSearchParams(page.filters);
    const filterKey = filters.toString();
    const query = new URLSearchParams({ limit: isLibrary ? 30 : 80, ...page.filters });
    if (isLibrary) query.set("kind", page.kind);
    const endpoint = isLibrary ? "/memory/catalog" : "/memory/relationships";
    const [response, scopes, counts, pinned] = await Promise.all([
      page.kind === "persona" ? request("/config") : request(endpoint + "?" + query),
      !memoryConsole.scopes || refresh ? request("/memory/scopes") : null,
      isLibrary && (refresh || page.countKey !== filterKey) ? request("/memory/catalog?" + filters) : null,
      isLibrary && page.pin ? request("/memory/catalog?" + new URLSearchParams({
        kind: page.kind, id: page.pin, archived: true,
      })) : null,
    ]);
    if (!current()) return;
    const { data } = response;
    if (scopes) {
      memoryConsole.scopes = scopes.data.items;
      memoryConsole.scopesNext = scopes.data.next_cursor;
    }
    if (counts) {
      page.counts = Object.fromEntries(counts.data.items.map(({ kind, count }) => [kind, count]));
      page.countKey = filterKey;
    }
    if (page.kind === "persona") {
      applyConfig(response);
    }
    page.items = data.items || [];
    page.pinned = pinned?.data.items[0];
    page.pin = null;
    page.next = data.next_cursor;
    page.truncated = data.truncated;
    if (isLibrary) renderLibrary(root);
    else renderRelationships(root);
  } catch (error) {
    if (current()) root.replaceChildren(el("div", "card timeline-empty", error.message));
  }
}

function renderLibrary(root) {
  const page = memoryConsole.memories;
  const nav = el("nav", "card library-tree");
  nav.setAttribute("aria-label", "记忆目录");
  for (const [group, kinds] of memoryGroups) {
    const branch = el("details");
    branch.open = page.expanded.has(group) || Object.hasOwn(kinds, page.kind);
    branch.addEventListener("toggle", () => {
      if (!nav.isConnected) return;
      if (branch.open) page.expanded.add(group);
      else page.expanded.delete(group);
    });
    branch.append(el("summary", "", group));
    for (const [kind, name] of Object.entries(kinds)) {
      const entry = button("", "library-branch", () => {
        if (page.kind === kind || !leaveMemoryEditor()) return;
        page.kind = kind;
        page.selected = null;
        page.expanded.add(group);
        loadMemoryConsole("memories");
      });
      entry.append(el("span", "", name));
      if (page.counts[kind] !== undefined) entry.append(el("small", "", page.counts[kind]));
      if (page.kind === kind) entry.setAttribute("aria-current", "page");
      branch.append(entry);
    }
    const destination = {"自我与偏好":["生活与兴趣","life"],"近况与意图":["待办与足迹","life"],"知识与收藏":["笔记与收藏","library"]}[group];
    if(destination)branch.append(button(destination[0]+" →","library-branch",()=>{location.hash=destination[1];}));
    nav.append(branch);
  }
  const explorer = el("div", "memory-explorer");
  const layout = el("div", "library-layout");
  explorer.append(nav, layout);
  root.replaceChildren(scopeFilters("memories"), explorer);

  if (page.kind === "persona") {
    const card = el("section", "card library-persona");
    const heading = el("div", "panel-heading");
    heading.append(el("h2", "", "当前生效的核心人格"), button("查看设置", "secondary small", () => {
      state.group = "model";
      $("settings-search").value = "persona.system_prompt";
      $("modified-only").checked = false;
      location.hash = "settings";
    }));
    const value = state.config.effective?.["persona.system_prompt"];
    card.append(heading, el(value ? "pre" : "p", value ? "editor-body memory-text" : "timeline-empty",
      value || "使用写令牌连接后可查看核心人格原文。"));
    layout.append(card);
    return;
  }
  const list = el("section", "card");
  const header = el("div", "panel-heading");
  const more = button("加载更多", "secondary small", async () => {
    if (!page.next) return;
    more.disabled = true;
    const version = memoryConsole.version;
    try {
      const query = new URLSearchParams({ kind: page.kind, limit: 30, ...page.filters, cursor: page.next });
      const { data } = await request("/memory/catalog?" + query);
      if (state.view !== "memories" || version !== memoryConsole.version) return;
      page.items.push(...data.items);
      page.next = data.next_cursor;
      renderList();
    } catch (error) {
      setNotice(error.message, "danger");
    } finally {
      more.disabled = false;
    }
  });
  header.append(el("h2", "", memoryKinds[page.kind]), more);
  const rows = el("div", "library-rows");
  list.append(header, rows);
  rows.tabIndex = -1;
  const details = el("section", "card library-detail");
  details.addEventListener("click", (event) => {
    if (!event.target.closest(".memory-back")) return;
    rows.focus({ preventScroll: true });
    list.scrollIntoView({ block: "start" });
  });
  layout.append(list, details);


  function renderList() {
    more.hidden = !page.next;
    rows.replaceChildren();
    const items = page.pinned && !page.items.some((item) => item.id === page.pinned.id)
      ? [page.pinned, ...page.items] : page.items;
    for (const item of items) {
      const row = button("", "library-row", () => {
        if (page.selected !== item.id) {
          if (!leaveMemoryEditor()) return;
          page.selected = item.id;
          const offset = rows.scrollTop;
          renderList();
          rows.scrollTop = offset;
          renderMemoryDetail(details, item);
        }
        if (matchMedia("(max-width: 920px)").matches) details.scrollIntoView({ block: "start" });
      });
      row.className = "library-row";
      row.setAttribute("aria-pressed", String(page.selected === item.id));
      row.append(el("strong", "", memoryTitle(item)),
        el("small", "", [scopeLabel(item), memoryStates[item.state], item.time_ms ? formatTime(item.time_ms) : ""].filter(Boolean).join(" · ")),
        el("span", "library-excerpt", memoryExcerpt(item)));
      rows.append(row);
    }
    if (!items.length) rows.append(el("p", "timeline-empty", "没有找到符合条件的记录。"));
  }

  const selected = page.items.find((item) => item.id === page.selected)
    || (page.pinned?.id === page.selected ? page.pinned : page.items[0]);
  page.selected = selected?.id ?? null;
  renderList();
  renderMemoryDetail(details, selected);
}

function renderMemoryDetail(detail, item) {
  if (!item) {
    detail.replaceChildren(el("p", "timeline-empty", "选择一条记录查看详情。"));
    return;
  }
  const heading = el("div", "panel-heading");
  heading.append(el("h2", "", memoryTitle(item)),
    el("span", "badge " + (item.archived ? "warn" : "neutral"), memoryStates[item.state] || item.state));
  const content = el("div", "editor-body");
  content.append(el("p", "editor-scope", [memoryKinds[item.kind], scopeLabel(item) || "无会话范围", item.actor].filter(Boolean).join(" · ")));
  if (item.time_ms) content.append(el("p", "editor-time", formatTime(item.time_ms)));
  const back = el("button", "button secondary small memory-back", "返回列表");
  back.type = "button";
  heading.append(back);
  renderMemoryMetadata(content, item);
  if (item.kind === "recent") renderRecentUses(content, item, detail);
  if (state.config.can_write) renderIdentityBinding(content, item);
  const sources = el("div", "source-links");
  sources.append(el("span", "", "来源"));
  for (const seq of item.source_seqs) {
    sources.append(button("事件 #" + seq, "secondary small", () => {
      if (!leaveMemoryEditor()) return;
      state.jumpEvent = seq;
      location.hash = "turns";
    }));
  }
  if (item.source_seqs.length) content.append(sources);
  const fact = ["fact", "profile", "personal_interest"].includes(item.kind);
  const episode = ["episode", "shared_episode"].includes(item.kind);
  if (item.archived || (!fact && !episode)) {
    if (item.value) content.append(el("p", "memory-text", item.value));
    if (item.kind === "relationship" || item.kind === "familiar" || item.kind === "identity") {
      content.append(button("查看关系图谱", "secondary small", () => {
        if (!leaveMemoryEditor()) return;
        memoryConsole.relationships.filters = item.client_id ? {
          platform: item.client_id, account: item.account, conversation: item.conversation,
        } : {};
        memoryConsole.relationships.selected = item.kind === "relationship" ? item.id : null;
        memoryConsole.relationships.focus = null;
        location.hash = "relationships";
      }));
    }
    if (item.kind === "shared_interest") {
      content.append(button("查看来源情景", "secondary small", () => {
        if (!leaveMemoryEditor()) return;
        const page = memoryConsole.memories;
        page.kind = "shared_episode";
        page.selected = page.pin = item.metadata.episode_id;
        loadMemoryConsole("memories");
      }));
    }
  } else {
    const form = el("form", "memory-editor");
    const topic = editorInput(item.topic, { maxLength: 96 });
    topic.required = true;
    if (episode) form.append(labeledControl("主题", topic));
    const value = editorInput(item.value, { area: true, maxLength: episode ? 512 : 1024 });
    value.required = true;
    form.append(labeledControl(episode ? "摘要" : "记忆内容", value));
    const importance = el("select", "field-input");
    for (const [key, label] of [["1","低"],["2","普通"],["3","重要"]]) appendOption(importance,key,label);
    importance.value = String(item.importance);
    if (episode) form.append(labeledControl("重要程度", importance));
    for (const control of [topic, value, importance]) control.disabled = !state.config.can_write;
    if (state.config.can_write) {
      const actions = el("div", "editor-actions");
      const submit = el("button", "button primary", "保存记忆");
      submit.type = "submit";
      submit.disabled = true;
      actions.append(submit);
      if (episode && item.actor) actions.append(button("添加关联关系", "secondary", () => {
        if (!leaveMemoryEditor()) return;
        memoryConsole.pendingEpisode = item.id;
        location.hash = "relationships";
      }));
      form.append(actions);
      form.addEventListener("input", () => {
        memoryConsole.dirty = value.value !== item.value
          || (episode && (topic.value !== item.topic || Number(importance.value) !== item.importance));
        submit.disabled = !memoryConsole.dirty || memoryConsole.saving;
      });
      form.addEventListener("submit", (event) => {
        event.preventDefault();
        if (submit.disabled) return;
        const body = { kind: episode ? "episode" : "fact", expected_revision: item.revision };
        if (episode) Object.assign(body, {
          topic: topic.value, summary: value.value, importance: Number(importance.value),
        });
        else body.value = value.value;
        saveMemoryConsole("/memory/library/" + item.id, "PATCH", body, "记忆已更新。", submit);
      });
    }
    content.append(form);
  }
  detail.replaceChildren(heading, content);
}

function memoryExcerpt(item) {
  return item.value || (item.metadata?.parts || []).map((part) => partLabels[part.type] || part.type).join("、") || "";
}

function renderMemoryMetadata(content, item) {
  const metadata = el("dl", "memory-metadata");
  for (const [key, value] of Object.entries(item.metadata || {})) {
    if (!metadataLabels[key] || value == null || value === "" || Array.isArray(value) && !value.length) continue;
    const display = key.endsWith("_ms") ? formatTime(value)
      : key === "audience" ? ({ conversation: "当前会话", linked_private: "已绑定的私聊" }[value] || value)
      : Array.isArray(value) ? value.join("、")
      : typeof value === "boolean" || ["shareable", "invited"].includes(key) ? (value ? "是" : "否") : String(value);
    metadata.append(el("dt", "", metadataLabels[key]), el("dd", "", display));
  }
  const details = el("details", "setting-details");
  details.append(el("summary", "", "记录详情"));
  if (metadata.childElementCount) details.append(metadata);
  const parts = item.metadata?.parts || [];
  if (parts.length) {
    const attachments = el("ul", "memory-parts");
    for (const part of parts) {
      attachments.append(el("li", "", [partLabels[part.type] || part.type, part.name, part.label, part.mime, part.summary, part.id].filter(Boolean).join(" · ")));
    }
    details.append(attachments);
  }
  if (details.childElementCount > 1) content.append(details);
}

function renderRecentUses(content, item, detail) {
  const section = el("details", "memory-uses");
  section.append(el("summary", "", "查看实际引用的回合"));
  const rows = el("div", "source-links");
  let cursor = null;
  const load = button("读取回合", "secondary small", async () => {
    load.disabled = true;
    try {
      const page = cursor === null ? "" : "?cursor=" + encodeURIComponent(cursor);
      const { data } = await request("/memory/catalog/recent/" + item.id + "/uses" + page);
      if (!detail.contains(section)) return;
      for (const id of data.items) rows.append(button("回合 #" + id, "secondary small", () => {
        if (!leaveMemoryEditor()) return;
        state.jumpTurn = id;
        location.hash = "turns";
      }));
      if (!data.items.length) rows.append(el("p", "", "没有保存的回合引用。"));
      cursor = data.next_cursor;
      load.hidden = cursor == null;
      load.textContent = "加载更多回合";
    } catch (error) {
      setNotice(error.message, "danger");
    } finally {
      load.disabled = false;
    }
  });
  section.append(rows, load);
  content.append(section);
}

function renderIdentityBinding(parent, item) {
  const identity = { scope: { client_id: item.client_id, account: item.account, conversation: item.conversation },
    actor: item.actor };
  if (item.kind === "identity") {
    const unlink = button("解除身份绑定", "secondary", () => {
      saveMemoryConsole("/identities/unlink", "POST", identity, "已解除身份绑定。", unlink);
    });
    parent.append(unlink);
    return;
  }
  if (item.kind !== "history" || item.metadata.event_kind !== "message" ||
      !["direct", "group"].includes(item.metadata.conversation_kind)) return;
  const details = el("details", "new-edge");
  details.append(el("summary", "", "绑定发言人身份"));
  const form = el("form", "editor-body");
  const id = editorInput(item.metadata.person_id || "", { maxLength: 128 });
  id.required = true;
  form.append(labeledControl("人物 ID", id), el("p", "editor-time", "为同一个人的不同账号或群身份填入相同的 ID。"));
  const save = el("button", "button primary", "保存身份绑定");
  save.type = "submit";
  form.append(save);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const personId = id.value.trim();
    if (personId) saveMemoryConsole("/identities/link", "POST", { person_id: personId, identity }, "已保存身份绑定。", save);
  });
  details.append(form);
  parent.append(details);
}

async function saveMemoryConsole(path, method, body, message, control) {
  if (memoryConsole.saving) return;
  const view = state.view;
  const token = state.token;
  memoryConsole.saving = true;
  control.disabled = true;
  try {
    const { data } = await request(path, { method, body, token });
    if (token !== state.token || view !== state.view) return;
    if (path.startsWith("/identities/") && !data.changed) {
      setNotice("身份绑定没有变更。", "warn");
      return;
    }
    memoryConsole.dirty = false;
    if (view === "relationships" && method === "POST") {
      memoryConsole.relationships.selected = data.id;
      memoryConsole.relationships.focus = null;
    }
    await loadMemoryConsole(view, true);
    setNotice(message, "good");
  } catch (error) {
    if (token === state.token && view === state.view) setNotice(error.message, "danger");
  } finally {
    memoryConsole.saving = false;
    control.disabled = false;
  }
}

function relationNodes(edge) {
  const scope = [edge.client_id, edge.account, edge.conversation];
  const actorKey = (actor) => edge.account_actor
    ? ["account-actor", edge.client_id, edge.account, actor]
    : [...scope, "actor", actor];
  const actor = edge.actor_person ? ["person", edge.actor_person] : actorKey(edge.actor);
  const peer = edge.with_kira ? ["assistant", "kira"] : edge.peer_person ? ["person", edge.peer_person]
    : edge.group_room ? actorKey(edge.peer) : [...scope, "peer", edge.peer];
  return [JSON.stringify(actor), JSON.stringify(peer)];
}

function relationshipLabel(edge) {
  if (edge.episode_id != null) return edge.relation;
  return { familiar: "熟人", invited_contact: "曾邀请主动联系" }[edge.relation] || edge.relation;
}

function renderRelationships(root) {
  const page = memoryConsole.relationships;
  const layout = el("div", "graph-layout");
  const graph = el("section", "card graph-card");
  const header = el("div", "panel-heading");
  const title = el("h2", "", "会话关系");
  const controls = el("div", "graph-controls");
  const zoomOut = button("−", "secondary small", () => scene.zoom(0.8));
  const zoomIn = button("+", "secondary small", () => scene.zoom(1.25));
  zoomOut.setAttribute("aria-label", "缩小图谱");
  zoomIn.setAttribute("aria-label", "放大图谱");
  controls.append(zoomOut, zoomIn, button("适应画布", "secondary small", () => scene.reset()));
  header.append(title, controls);
  const stage = el("div", "graph-stage");
  const canvas = el("canvas", "relation-canvas", "会话关系。可在右侧列表选择并编辑关系。");
  canvas.setAttribute("aria-label", "关系图谱，拖动节点调整位置，拖动空白处平移，滚轮缩放，点选节点查看关联");
  stage.append(canvas);
  if (!page.items.length) {
    const enabled = Number(state.config.effective?.["memory.semantic_calls_per_day"]);
    stage.append(el("p", "graph-empty", enabled === 0
      ? "当前没有关系。配置中的「每日空闲整理额度」大于 0 后，Kira 才会整理群聊关系。"
      : "当前筛选下还没有关系。Kira 会在空闲整理时提取有来源的关系。"));
  }
  const legend = el("div", "graph-legend");
  const actor = el("span", "", "会话发言人");
  actor.prepend(el("i", "node-dot actor"));
  const peer = el("span", "", "关系对象");
  peer.prepend(el("i", "node-dot peer"));
  legend.append(actor, peer, el("span", "", "虚线 · 推测"), el("span", "", page.items.length + " 条关系" + (page.truncated ? " · 可进一步缩小筛选范围" : "")));
  graph.append(header, stage, legend);
  const panel = el("section", "card graph-panel");
  layout.append(graph, panel);
  root.replaceChildren(scopeFilters("relationships"), layout);

  const scene = createRelationshipScene(canvas, page.items, (node) => {
    if (!leaveMemoryEditor()) return;
    page.focus = page.focus === node ? null : node;
    page.selected = null;
    renderPanel();
  });
  memoryConsole.cleanupGraph = scene.destroy;

  function renderPanel() {
    const header = el("div", "panel-heading");
    header.append(el("h2", "", "关系详情"));
    if (page.focus) header.append(button("清除聚焦", "secondary small", () => {
      if (!leaveMemoryEditor()) return;
      page.focus = null;
      page.selected = null;
      renderPanel();
    }));
    const links = page.focus ? page.items.filter((edge) => relationNodes(edge).includes(page.focus)) : page.items;
    const selected = links.find((edge) => edge.id === page.selected);
    scene.highlight(page.focus || (selected && relationNodes(selected)[0]) || null);
    const list = el("div", "relationship-list");
    for (const edge of links) {
      const item = button("", "library-row", () => {
        if (edge.id === page.selected || !leaveMemoryEditor()) return;
        page.selected = edge.id;
        renderPanel();
      });
      item.className = "library-row";
      item.setAttribute("aria-pressed", String(edge.id === page.selected));
      item.append(el("strong", "", (edge.actor_name || edge.actor) + " → " + (edge.peer_name || edge.peer)), el("span", "badge neutral", relationshipLabel(edge)),
        el("span", edge.confidence === "inferred" ? "badge warn" : "badge good",
          edge.confidence === "inferred" ? "推测" : "已确认"), el("small", "", scopeLabel(edge)));
      list.append(item);
    }
    if (!links.length) list.append(el("p", "timeline-empty", "这里会显示选中节点的关联。"));
    panel.replaceChildren(header, list);
    if (selected?.episode_id != null) panel.append(renderEdgeEditor(selected));
    else if (selected) panel.append(el("p", "editor-time", "此关系来自会话历史 · 来源事件 #" + selected.source_seq));
    if (state.config.can_write) {
      const create = el("details", "new-edge");
      create.open = Boolean(memoryConsole.pendingEpisode);
      create.append(el("summary", "", "添加关系"), renderEdgeEditor(null, memoryConsole.pendingEpisode));
      panel.append(create);
    }
    memoryConsole.pendingEpisode = null;
  }
  renderPanel();
}

function renderEdgeEditor(edge, episodeId = null) {
  const form = el("form", "editor-body memory-editor edge-editor");
  const origin = editorInput(String(edge?.episode_id ?? episodeId ?? ""), { placeholder: "情景记忆 ID" });
  origin.inputMode = "numeric";
  origin.pattern = "[0-9]+";
  origin.maxLength = 19;
  origin.required = true;
  if (!edge) form.append(labeledControl("来源情景 ID", origin));
  const peer = editorInput(edge?.with_kira ? "Kira" : edge?.peer ?? "", { maxLength: edge?.group_room ? 256 : 64, placeholder: edge?.group_room ? "群成员 ID" : "例如 小岚" });
  const relation = editorInput(edge?.relation ?? "", { maxLength: 64, placeholder: "例如 一起维护项目" });
  peer.required = true;
  relation.required = true;
  peer.disabled = !state.config.can_write || Boolean(edge?.with_kira);
  relation.disabled = !state.config.can_write;
  form.append(labeledControl(edge?.group_room ? "关系对象 ID" : "关系对象", peer), labeledControl("关系", relation));
  if (edge) {
    form.append(el("p", "editor-time", "来源情景 #" + edge.episode_id + " · 事件 #" + edge.source_seq));
  }
  if (state.config.can_write) {
    const actions = el("div", "editor-actions");
    const save = el("button", "button primary", edge ? "保存关系" : "添加关系");
    save.type = "submit";
    save.disabled = Boolean(edge);
    actions.append(save);
    const confirm = edge?.confidence === "inferred" ? button("确认关系", "secondary", (event) => {
      saveMemoryConsole("/memory/relationships/" + edge.id, "PATCH", { expected_revision: edge.revision },
        "关系已确认。", event.currentTarget);
    }) : null;
    if (confirm) actions.append(confirm);
    if (edge) actions.append(button("停用关系", "secondary", (event) => {
      if (window.confirm("停用后，这条关系将从图谱和记忆召回中移除。继续？")) {
        saveMemoryConsole("/memory/relationships/" + edge.id, "PATCH", { expected_revision: edge.revision, retire: true },
          "关系已停用。", event.currentTarget);
      }
    }));
    form.append(actions);
    form.addEventListener("input", () => {
      memoryConsole.dirty = edge ? (!edge.with_kira && peer.value !== edge.peer) || relation.value !== edge.relation
        : Boolean(peer.value || relation.value);
      save.disabled = !memoryConsole.dirty || memoryConsole.saving;
      if (confirm) confirm.disabled = memoryConsole.dirty || memoryConsole.saving;
    });
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (save.disabled) return;
      const content = edge?.with_kira ? { relation: relation.value } : { peer: peer.value, relation: relation.value };
      if (edge) saveMemoryConsole("/memory/relationships/" + edge.id, "PATCH",
        { ...content, expected_revision: edge.revision }, "关系已更新。", save);
      else {
        const id = Number(origin.value);
        if (!Number.isSafeInteger(id) || id <= 0) {
          setNotice("请输入有效的情景 ID。", "danger");
          return;
        }
        saveMemoryConsole("/memory/relationships", "POST", { ...content, episode_id: id }, "关系已添加。", save);
      }
    });
  }
  return form;
}

function createRelationshipScene(canvas, items, select) {
  const ctx = canvas.getContext("2d");
  const byId = new Map();
  const links = items.map((edge) => {
    const ids = relationNodes(edge);
    const nodes = ids.map((id, index) => {
      if (!byId.has(id)) {
        const count = byId.size;
        const angle = count * 2.399963;
        const radius = 28 + 15 * Math.sqrt(count);
        byId.set(id, { id, title: index ? (edge.peer_name || edge.peer) : (edge.actor_name || edge.actor), type: index ? "peer" : "actor",
          x: Math.cos(angle) * radius, y: Math.sin(angle) * radius, degree: 0, vx: 0, vy: 0 });
      }
      const node = byId.get(id);
      node.degree++;
      return node;
    });
    return [...nodes, edge.confidence === "inferred"];
  });
  const nodes = [...byId.values()];
  arrange(nodes, links);
  const radius = (node) => 6 + Math.min(node.degree, 5) * 1.4;
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
  let tug = null, settleFrame = 0;
  let width = 1, height = 1, ratio = 1, scale = 1;
  let pan = { x: 0, y: 0 }, focus = null, hover = null, dragging = null;

  function screen(node) {
    const pulled = tug?.neighbors.has(node);
    return {
      x: width / 2 + pan.x + node.x * scale + (pulled ? tug.x : 0),
      y: height / 2 + pan.y + node.y * scale + (pulled ? tug.y : 0),
    };
  }
  function draw() {
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const colors = getComputedStyle(canvas);
    const active = dragging?.node?.id || hover || focus;
    const related = new Set(active ? [active] : []);
    for (const [from, to, inferred] of links) {
      const highlight = from.id === active || to.id === active;
      if (highlight) {
        related.add(from.id);
        related.add(to.id);
      }
      const a = screen(from), b = screen(to);
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.setLineDash(inferred ? [5, 4] : []);
      ctx.lineWidth = highlight ? 2 : 1.25;
      ctx.strokeStyle = colors.getPropertyValue(highlight ? "--graph-active" : "--graph-line");
      ctx.globalAlpha = active && !highlight ? .38 : 1;
      ctx.stroke();
    }
    ctx.setLineDash([]);
    for (const node of nodes) {
      const point = screen(node);
      const size = radius(node) * Math.max(.7, Math.min(scale, 1.5));
      ctx.beginPath();
      ctx.arc(point.x, point.y, size, 0, Math.PI * 2);
      ctx.fillStyle = colors.getPropertyValue(node.type === "actor" ? "--graph-actor" : "--graph-peer");
      ctx.globalAlpha = active && !related.has(node.id) ? .36 : 1;
      ctx.fill();
      if (active === node.id) {
        ctx.strokeStyle = colors.getPropertyValue("--graph-active");
        ctx.lineWidth = 2.5;
        ctx.stroke();
      }
      if (nodes.length < 24 || related.has(node.id) || scale > 1.45) {
        ctx.fillStyle = colors.getPropertyValue("--ink");
        ctx.font = "12px system-ui, sans-serif";
        ctx.textAlign = "center";
        ctx.fillText(Array.from(node.title).slice(0, 24).join(""), point.x, point.y + size + 15, 140);
      }
    }
    ctx.globalAlpha = 1;
  }
  function measure() {
    const box = canvas.getBoundingClientRect();
    width = box.width; height = box.height;
    ratio = Math.min(devicePixelRatio || 1, 2);
    canvas.width = Math.max(1, width * ratio);
    canvas.height = Math.max(1, height * ratio);
    draw();
  }
  function fit() {
    const xs = nodes.map((node) => node.x), ys = nodes.map((node) => node.y);
    const left = Math.min(0, ...xs), right = Math.max(0, ...xs);
    const top = Math.min(0, ...ys), bottom = Math.max(0, ...ys);
    scale = Math.max(.15, Math.min(1.45, (width - 92) / Math.max(80, right - left), (height - 80) / Math.max(80, bottom - top)));
    pan = { x: -(left + right) * scale / 2, y: -(top + bottom) * scale / 2 };
    draw();
  }
  function zoom(factor, x = width / 2, y = height / 2) {
    const next = Math.max(.12, Math.min(4, scale * factor));
    const change = next / scale;
    pan.x = x - width / 2 - (x - width / 2 - pan.x) * change;
    pan.y = y - height / 2 - (y - height / 2 - pan.y) * change;
    scale = next;
    draw();
  }
  function hit(x, y) {
    return [...nodes].reverse().find((node) => {
      const point = screen(node);
      return Math.hypot(point.x - x, point.y - y) < radius(node) * Math.max(1, Math.min(scale, 1.5)) + 4;
    });
  }
  function cursor(event) {
    const box = canvas.getBoundingClientRect();
    return { x: event.clientX - box.left, y: event.clientY - box.top };
  }
  function clearTug() {
    cancelAnimationFrame(settleFrame);
    settleFrame = 0;
    tug = null;
  }
  function settleTug() {
    if (!tug || reducedMotion.matches) {
      clearTug();
      draw();
      return;
    }
    const initial = tug;
    const start = performance.now();
    const tick = (now) => {
      const remaining = Math.max(0, 1 - (now - start) / 200) ** 3;
      tug = remaining ? { neighbors: initial.neighbors, x: initial.x * remaining, y: initial.y * remaining } : null;
      draw();
      settleFrame = remaining ? requestAnimationFrame(tick) : 0;
    };
    settleFrame = requestAnimationFrame(tick);
  }
  canvas.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || dragging) return;
    clearTug();
    const point = cursor(event);
    const node = hit(point.x, point.y);
    const neighbors = new Set();
    if (node && !reducedMotion.matches) {
      for (const [from, to] of links) {
        if (from === node && to !== node) neighbors.add(to);
        if (to === node && from !== node) neighbors.add(from);
      }
    }
    dragging = { ...point, pointer: event.pointerId, node, neighbors, motion: false, start: node ? { x: node.x, y: node.y } : { ...pan } };
    canvas.setPointerCapture(event.pointerId);
    draw();
  });
  canvas.addEventListener("pointermove", (event) => {
    const point = cursor(event);
    if (dragging) {
      if (dragging.pointer !== event.pointerId) return;
      const dx = point.x - dragging.x, dy = point.y - dragging.y;
      if (Math.hypot(dx, dy) > 3) dragging.motion = true;
      if (dragging.motion) {
        if (dragging.node) {
          dragging.node.x = dragging.start.x + dx / scale;
          dragging.node.y = dragging.start.y + dy / scale;
          if (dragging.neighbors.size) {
            const pull = Math.min(.17, 14 / Math.hypot(dx, dy));
            tug = { neighbors: dragging.neighbors, x: dx * pull, y: dy * pull };
          }
        } else {
          pan = { x: dragging.start.x + dx, y: dragging.start.y + dy };
        }
        draw();
      }
    } else {
      const selected = hit(point.x, point.y)?.id || null;
      if (selected !== hover) {
        hover = selected;
        draw();
      }
    }
  });
  function finishDrag(event) {
    if (dragging?.pointer !== event.pointerId) return;
    const point = cursor(event);
    const picked = event.type === "pointerup" ? hit(point.x, point.y) : null;
    const clicked = !dragging.motion && picked === dragging.node ? picked : null;
    dragging = null;
    hover = event.pointerType === "mouse" ? picked?.id || null : null;
    if (clicked) select(clicked.id);
    settleTug();
  }
  canvas.addEventListener("pointerup", finishDrag);
  canvas.addEventListener("lostpointercapture", finishDrag);
  canvas.addEventListener("pointerleave", () => { hover = null; draw(); });
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
    if (dragging) return;
    const point = cursor(event);
    zoom(Math.exp(-Math.max(-100, Math.min(100, event.deltaY)) * .004), point.x, point.y);
  }, { passive: false });
  const resize = new ResizeObserver(measure);
  resize.observe(canvas);
  window.addEventListener("console-theme", draw);
  measure();
  fit();
  return {
    zoom, reset: fit,
    highlight(id) { focus = id; draw(); },
    destroy() { clearTug(); resize.disconnect(); window.removeEventListener("console-theme", draw); },
  };
}

function arrange(nodes, links) {
  for (let pass = 0; pass < 85; pass++) {
    for (let i = 0; i < nodes.length; i++) {
      const a = nodes[i];
      for (let j = i + 1; j < nodes.length; j++) {
        const b = nodes[j];
        const dx = a.x - b.x, dy = a.y - b.y;
        const strength = 830 / Math.pow(Math.max(6, Math.hypot(dx, dy)), 2.5);
        a.vx += dx * strength; a.vy += dy * strength;
        b.vx -= dx * strength; b.vy -= dy * strength;
      }
    }
    for (const [a, b] of links) {
      const dx = a.x - b.x, dy = a.y - b.y;
      const distance = Math.max(1, Math.hypot(dx, dy));
      const spring = (distance - 86) * .027 / distance;
      a.vx -= dx * spring; a.vy -= dy * spring;
      b.vx += dx * spring; b.vy += dy * spring;
    }
    for (const node of nodes) {
      node.vx = (node.vx - node.x * .009) * .76;
      node.vy = (node.vy - node.y * .009) * .76;
      node.x += Math.max(-9, Math.min(9, node.vx));
      node.y += Math.max(-9, Math.min(9, node.vy));
    }
  }
}
