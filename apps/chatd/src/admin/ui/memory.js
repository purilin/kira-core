"use strict";

const memoryConsole = {
  scopes: null,
  version: 0,
  dirty: false,
  saving: false,
  cleanupGraph: null,
  pendingEpisode: null,
  memories: { kind: "episode", filters: {}, selected: null, items: [], next: null },
  relationships: { filters: {}, selected: null, focus: null, items: [] },
};

const memoryKinds = { episode: "情景", fact: "事实与习惯", history: "聊天记录" };

function resetMemoryConsole() {
  memoryConsole.version++;
  memoryConsole.scopes = null;
  memoryConsole.dirty = false;
  memoryConsole.saving = false;
  memoryConsole.pendingEpisode = null;
  memoryConsole.memories = { kind: "episode", filters: {}, selected: null, items: [], next: null };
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
  appendOption(platform, "", "所有平台");
  const clients = new Map((memoryConsole.scopes || []).map((entry) => [entry.client_id, entry.platform]));
  for (const [id, name] of clients) appendOption(platform, id, name);
  platform.value = page.filters.platform || "";
  const chooseRooms = (selected = "") => {
    conversation.replaceChildren();
    appendOption(conversation, "", "所有会话");
    const entries = (memoryConsole.scopes || []).filter((entry) => !platform.value || platform.value === entry.client_id);
    for (const entry of entries) {
      appendOption(conversation, JSON.stringify([entry.client_id, entry.account, entry.conversation]),
        (platform.value ? [entry.account, entry.conversation] : [entry.platform, entry.account, entry.conversation]).join(" / "));
    }
    conversation.value = selected;
    if (conversation.selectedIndex < 0) conversation.selectedIndex = 0;
  };
  chooseRooms(page.filters.conversation ? JSON.stringify([
    page.filters.platform, page.filters.account, page.filters.conversation,
  ]) : "");
  platform.addEventListener("change", () => chooseRooms());
  const submit = el("button", "button secondary", "筛选");
  submit.type = "submit";
  submit.prepend(icon("search"));
  form.append(platform, conversation, query, submit);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (!leaveMemoryEditor()) return;
    const room = conversation.value ? JSON.parse(conversation.value) : null;
    page.filters = {};
    if (platform.value) page.filters.platform = platform.value;
    if (room) [page.filters.platform, page.filters.account, page.filters.conversation] = room;
    if (query.value.trim()) page.filters.query = query.value.trim();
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
    const query = new URLSearchParams({ limit: view === "relationships" ? 80 : 30, ...page.filters });
    if (view === "memories") query.set("kind", page.kind);
    const endpoint = view === "memories" ? "/memory/library" : "/memory/relationships";
    const [{ data }, scopes] = await Promise.all([
      request(endpoint + "?" + query),
      !memoryConsole.scopes || refresh ? request("/memory/scopes") : null,
    ]);
    if (!current()) return;
    if (scopes) memoryConsole.scopes = scopes.data.items;
    page.items = data.items;
    page.next = data.next_cursor;
    page.truncated = data.truncated;
    if (view === "memories") renderLibrary(root);
    else renderRelationships(root);
  } catch (error) {
    if (current()) root.replaceChildren(el("div", "card timeline-empty", error.message));
  }
}

function renderLibrary(root) {
  const page = memoryConsole.memories;
  const tabs = el("nav", "groups library-tabs");
  tabs.setAttribute("aria-label", "记忆类型");
  for (const [kind, label] of Object.entries(memoryKinds)) {
    const tab = button(label, "", () => {
      if (page.kind === kind || !leaveMemoryEditor()) return;
      page.kind = kind;
      page.selected = null;
      loadMemoryConsole("memories");
    });
    tab.setAttribute("aria-pressed", String(page.kind === kind));
    tabs.append(tab);
  }
  const layout = el("div", "library-layout");
  const list = el("section", "card");
  const header = el("div", "panel-heading");
  const more = button("加载更多", "secondary small", async () => {
    if (!page.next) return;
    more.disabled = true;
    const version = memoryConsole.version;
    try {
      const query = new URLSearchParams({ kind: page.kind, limit: 30, ...page.filters, cursor: page.next });
      const { data } = await request("/memory/library?" + query);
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
  const details = el("section", "card library-detail");
  layout.append(list, details);
  root.replaceChildren(tabs, scopeFilters("memories"), layout);

  function renderList() {
    more.hidden = !page.next;
    rows.replaceChildren();
    for (const item of page.items) {
      const row = button("", "library-row", () => {
        if (page.selected === item.id || !leaveMemoryEditor()) return;
        page.selected = item.id;
        renderList();
        renderMemoryDetail(details, item);
      });
      row.className = "library-row";
      row.setAttribute("aria-pressed", String(page.selected === item.id));
      row.append(el("strong", "", item.kind === "history" ? item.actor || "入站事件" : item.topic),
        el("small", "", scopeLabel(item)), el("span", "library-excerpt", item.value));
      rows.append(row);
    }
    if (!page.items.length) rows.append(el("p", "timeline-empty", "没有找到符合条件的记录。"));
  }

  const selected = page.items.find((item) => item.id === page.selected) || page.items[0];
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
  heading.append(el("h2", "", item.kind === "history" ? item.actor || "聊天记录" : item.topic),
    el("span", "badge neutral mono", "#" + item.id));
  const content = el("div", "editor-body");
  content.append(el("p", "editor-scope", scopeLabel(item)), el("p", "editor-time", formatTime(item.time_ms)));
  const sources = el("div", "source-links");
  sources.append(el("span", "", "来源"));
  for (const seq of item.source_seqs) {
    sources.append(button("事件 #" + seq, "secondary small", () => {
      if (!leaveMemoryEditor()) return;
      state.jumpEvent = seq;
      location.hash = "turns";
    }));
  }
  content.append(sources);
  if (item.kind === "history") {
    content.append(el("p", "chat-excerpt", item.value));
    for (const reply of item.replies || []) {
      const block = el("div", "chat-reply");
      block.append(el("strong", "", "Kira · 已发送"), el("p", "chat-excerpt", reply));
      content.append(block);
    }
  } else {
    const form = el("form", "memory-editor");
    const topic = editorInput(item.topic, { maxLength: 96 });
    topic.required = true;
    if (item.kind === "episode") form.append(labeledControl("主题", topic));
    const value = editorInput(item.value, { area: true, maxLength: item.kind === "episode" ? 512 : 1024 });
    value.required = true;
    form.append(labeledControl(item.kind === "episode" ? "摘要" : "记忆内容", value));
    const importance = el("select", "field-input");
    for (const [key, label] of [["1","低"],["2","普通"],["3","重要"]]) appendOption(importance,key,label);
    importance.value = String(item.importance);
    if (item.kind === "episode") form.append(labeledControl("重要程度", importance));
    for (const control of [topic, value, importance]) control.disabled = !state.config.can_write;
    if (state.config.can_write) {
      const actions = el("div", "editor-actions");
      const submit = el("button", "button primary", "保存记忆");
      submit.type = "submit";
      submit.disabled = true;
      actions.append(submit);
      if (item.kind === "episode" && item.actor) actions.append(button("添加关联关系", "secondary", () => {
        if (!leaveMemoryEditor()) return;
        memoryConsole.pendingEpisode = item.id;
        location.hash = "relationships";
      }));
      form.append(actions);
      form.addEventListener("input", () => {
        memoryConsole.dirty = value.value !== item.value
          || (item.kind === "episode" && (topic.value !== item.topic || Number(importance.value) !== item.importance));
        submit.disabled = !memoryConsole.dirty || memoryConsole.saving;
      });
      form.addEventListener("submit", (event) => {
        event.preventDefault();
        if (submit.disabled) return;
        const body = { kind: item.kind, expected_revision: item.revision };
        if (item.kind === "episode") Object.assign(body, {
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

async function saveMemoryConsole(path, method, body, message, control) {
  if (memoryConsole.saving) return;
  const view = state.view;
  const token = state.token;
  memoryConsole.saving = true;
  control.disabled = true;
  try {
    const { data } = await request(path, { method, body, token });
    if (token !== state.token || view !== state.view) return;
    memoryConsole.dirty = false;
    if (view === "relationships" && method === "POST") {
      memoryConsole.relationships.selected = data.id;
      memoryConsole.relationships.focus = null;
    }
    await loadMemoryConsole(view);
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
  return [JSON.stringify([...scope, "actor", edge.actor]), JSON.stringify([...scope, "peer", edge.peer])];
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
  canvas.setAttribute("aria-label", "关系图谱，拖动平移，滚轮缩放，点选节点查看关联");
  stage.append(canvas);
  if (!page.items.length) stage.append(el("p", "graph-empty", "当前筛选下还没有关系。"));
  const legend = el("div", "graph-legend");
  const actor = el("span", "", "会话发言人");
  actor.prepend(el("i", "node-dot actor"));
  const peer = el("span", "", "关系对象");
  peer.prepend(el("i", "node-dot peer"));
  legend.append(actor, peer, el("span", "", page.items.length + " 条关系" + (page.truncated ? " · 可进一步缩小筛选范围" : "")));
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
      item.append(el("strong", "", edge.actor + " → " + edge.peer), el("span", "badge neutral", edge.relation),
        el("small", "", scopeLabel(edge)));
      list.append(item);
    }
    if (!links.length) list.append(el("p", "timeline-empty", "这里会显示选中节点的关联。"));
    panel.replaceChildren(header, list);
    if (selected) panel.append(renderEdgeEditor(selected));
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
  const peer = editorInput(edge?.peer ?? "", { maxLength: 64, placeholder: "例如 小岚" });
  const relation = editorInput(edge?.relation ?? "", { maxLength: 64, placeholder: "例如 一起维护项目" });
  peer.required = true;
  relation.required = true;
  peer.disabled = relation.disabled = !state.config.can_write;
  form.append(labeledControl("关系对象", peer), labeledControl("关系", relation));
  if (edge) {
    form.append(el("p", "editor-time", "来源情景 #" + edge.episode_id + " · 事件 #" + edge.source_seq));
  }
  if (state.config.can_write) {
    const actions = el("div", "editor-actions");
    const save = el("button", "button primary", edge ? "保存关系" : "添加关系");
    save.type = "submit";
    save.disabled = Boolean(edge);
    actions.append(save);
    if (edge) actions.append(button("停用关系", "secondary", (event) => {
      if (window.confirm("停用后，这条关系将从图谱和记忆召回中移除。继续？")) {
        saveMemoryConsole("/memory/relationships/" + edge.id, "PATCH", { expected_revision: edge.revision, retire: true },
          "关系已停用。", event.currentTarget);
      }
    }));
    form.append(actions);
    form.addEventListener("input", () => {
      memoryConsole.dirty = edge ? peer.value !== edge.peer || relation.value !== edge.relation
        : Boolean(peer.value || relation.value);
      save.disabled = !memoryConsole.dirty || memoryConsole.saving;
    });
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (save.disabled) return;
      const content = { peer: peer.value, relation: relation.value };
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
        byId.set(id, { id, title: index ? edge.peer : edge.actor, type: index ? "peer" : "actor",
          x: Math.cos(angle) * radius, y: Math.sin(angle) * radius, degree: 0, vx: 0, vy: 0 });
      }
      const node = byId.get(id);
      node.degree++;
      return node;
    });
    return nodes;
  });
  const nodes = [...byId.values()];
  arrange(nodes, links);
  const radius = (node) => 6 + Math.min(node.degree, 5) * 1.4;
  let width = 1, height = 1, ratio = 1, scale = 1;
  let pan = { x: 0, y: 0 }, focus = null, hover = null, dragging = null;

  const screen = (node) => ({ x: width / 2 + pan.x + node.x * scale, y: height / 2 + pan.y + node.y * scale });
  function draw() {
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const colors = getComputedStyle(canvas);
    const active = hover || focus;
    const related = new Set(active ? [active] : []);
    for (const [from, to] of links) {
      const highlight = from.id === active || to.id === active;
      if (highlight) {
        related.add(from.id);
        related.add(to.id);
      }
      const a = screen(from), b = screen(to);
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.lineWidth = highlight ? 2 : 1.25;
      ctx.strokeStyle = colors.getPropertyValue(highlight ? "--graph-active" : "--graph-line");
      ctx.globalAlpha = active && !highlight ? .38 : 1;
      ctx.stroke();
    }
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
    pan = { x: 0, y: 0 };
    const horizontal = Math.max(40, ...nodes.map((node) => Math.abs(node.x)));
    const vertical = Math.max(40, ...nodes.map((node) => Math.abs(node.y)));
    scale = Math.max(.15, Math.min(1.45, (width - 92) / (2 * horizontal), (height - 80) / (2 * vertical)));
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
  canvas.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    const point = cursor(event);
    dragging = { ...point, motion: false, start: { ...pan } };
    canvas.setPointerCapture(event.pointerId);
  });
  canvas.addEventListener("pointermove", (event) => {
    const point = cursor(event);
    if (dragging) {
      const dx = point.x - dragging.x, dy = point.y - dragging.y;
      if (Math.hypot(dx, dy) > 3) dragging.motion = true;
      if (dragging.motion) {
        pan = { x: dragging.start.x + dx, y: dragging.start.y + dy };
        draw();
      }
    } else {
      const selected = hit(point.x, point.y)?.id || null;
      if (selected !== hover) {
        hover = selected;
        canvas.classList.toggle("has-node", Boolean(hover));
        draw();
      }
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    const point = cursor(event);
    const clicked = dragging && !dragging.motion ? hit(point.x, point.y) : null;
    dragging = null;
    if (clicked) select(clicked.id);
  });
  canvas.addEventListener("pointercancel", () => { dragging = null; });
  canvas.addEventListener("pointerleave", () => { hover = null; draw(); });
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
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
    destroy() { resize.disconnect(); window.removeEventListener("console-theme", draw); },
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
