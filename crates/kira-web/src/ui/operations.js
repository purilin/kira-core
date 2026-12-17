"use strict";

const labels = {
  agy_missing: "chatd 找不到 agy。请检查安装路径。",
  agy_setup_required: "请先保存 Gemini API Key，或检查服务账号的 Antigravity 登录。",
  agy_models_failed: "agy 无法列出模型。请检查服务账号登录和 CLI 版本。",
  agy_models_empty: "agy 没有返回可识别的模型。",
  agy_timeout: "查询 Antigravity 超时。",
  agy_unavailable: "chatd 无法启动 agy。请检查安装路径。",
  agy_level_probe_failed: "无法读取这个模型的档位，请检查模型 ID 和 agy 登录状态。",
  agy_busy: "正在查询 Antigravity，请稍后再试。",
};
let modelCatalog, scopeRequest, activityQuery, overviewVersion, logsVersion, logTimer, logQuery;

let closeGoogleLogin;
window.addEventListener("pagehide", () => closeGoogleLogin?.());

function resetOperations() {
  closeGoogleLogin?.();
  modelCatalog = null;
  scopeRequest = null;
  activityQuery = { days: 1 };
  overviewVersion = 0;
  logsVersion = 0;
  clearTimeout(logTimer);
  logQuery = {};
}

function imageCredentials() {
  const endpoint = value => (value || "https://api.openai.com/v1").replace(/\/+$/, "");
  const canWrite = Boolean(state.config.can_write);
  const current = endpoint(state.config.effective["image_generation.base_url"]);
  const path = canWrite ? "/images/credentials?base_url=" + encodeURIComponent(current) : "/images/credentials";
  const token = state.token;
  const root = el("div", "model-credentials");
  const status = el("p", "operation-status", "正在读取认证状态…");
  status.setAttribute("role", "status");
  const input = el("input", "field-input");
  input.type = "password";
  input.autocomplete = "new-password";
  input.maxLength = 1024;
  const save = button("保存 API Key", "secondary small", () => update("PUT", { api_key: input.value.trim() }));
  const clear = button("移除已保存密钥", "secondary small", () => update("DELETE"));
  clear.hidden = true;
  save.disabled = true;
  const sources = { stored_key: "图像服务密钥已隐藏，无需重复填写。", environment_key: "来自 KIRA_IMAGE_API_KEY。", unbound_key: "旧密钥未绑定服务地址，请核对地址后重新保存密钥。", endpoint_mismatch:"环境密钥绑定了其他地址，请为当前地址单独保存密钥。", unreadable:"密钥文件读取失败，请检查权限或重新保存。", missing: "请填写图像服务的密钥。" };
  function show(data) {
    if (!root.isConnected || state.token !== token) return;
    status.replaceChildren(credentialBadge(data.source)," "+(sources[data.source] || sources.missing));
    input.placeholder=!["stored_key","environment_key"].includes(data.source) ? "输入图像 API Key" : "仅更换时填写新密钥";
    clear.hidden = !["stored_key","unbound_key"].includes(data.source);
  }
  async function update(method, body) {
    if (endpoint(draftValue("image_generation.base_url")) !== current) {
      status.textContent = "请先保存图像服务地址，等新配置生效后再管理密钥。";
      return;
    }
    if (method==="DELETE" && !confirm("移除 "+current+" 的本机密钥？如有匹配的环境密钥，将恢复使用。")) return;
    save.disabled = clear.disabled = input.disabled = true;
    try {
      const { data } = await request(path, { method, body, token });
      input.value = "";
      show(data);
    } catch (error) {
      status.textContent = error.code==="image_endpoint_changed" ? "地址已变化，请刷新配置再操作。" : error.message;
    } finally {
      input.disabled = clear.disabled = false;
      save.disabled = !input.value.trim();
    }
  }
  request(path, { token }).then(({ data }) => show(data)).catch(error => { status.textContent = error.message; });
  root.append(el("p","prompt-note",canWrite ? "密钥仅用于已生效的地址 "+current : "密钥仅用于当前已生效的图像服务地址（只读模式已隐藏地址）"),status);
  if (canWrite) {
    input.addEventListener("input", () => { save.disabled = !input.value.trim(); });
    root.append(labeledControl("图像 API Key", input), save, clear);
  }
  return root;
}

function googleCredentials() {
  const path = "/models/google-acp/credentials";
  const token = state.token;
  let updating = false;
  const root = el("div", "model-credentials");
  const status = el("p", "operation-status", "正在读取认证状态…");
  status.setAttribute("role", "status");
  const sources = {
    stored_key: "当前使用 Gemini API Key，无需再登录账号。",
    stored_account: "当前使用 Antigravity 账号，无需填写密钥。可点「刷新可用模型」检查登录是否仍有效。",
    environment_key: "当前使用 GEMINI_API_KEY，无需重复填写。",
    account_directory: "当前使用 KIRA_GOOGLE_ACP_HOME。可点「刷新可用模型」检查账号状态。",
    missing: "请登录 Google 账号或填写 Gemini API Key，任选一种即可。",
  };
  const choices=el("details","google-auth-options");
  const label=el("summary","","选择登录方式");
  const feedback=el("p","operation-status");
  feedback.setAttribute("role","status");
  function describe(source) {
    choices.open=source==="missing";
    label.textContent=choices.open ? "选择登录方式" : "重新登录或更换密钥";
    status.replaceChildren(source==="missing" ? el("span","badge warn","未配置认证") : credentialBadge(source)," "+sources[source]);
  }
  root.append(status);
  request(path, { token }).then(({ data }) => {
    if (!updating && root.isConnected && state.token === token) describe(data.source);
  }).catch(error => {
    if (!updating && root.isConnected && state.token === token) {
      status.textContent = "无法读取 Google 登录状态 · "+error.message;
      choices.open=true;
    }
  });
  if (!state.config.can_write) return root;
  const input = el("input", "field-input");
  input.type = "password";
  input.autocomplete = "new-password";
  input.spellcheck = false;
  input.maxLength = 1024;
  input.placeholder = "输入新的 Gemini API Key";
  const save = button("保存 API Key", "secondary small", async () => {
    const value = input.value.trim();
    if (!value) return;
    updating = true;
    input.disabled = save.disabled = true;
    try {
      await request(path, { method: "PUT", body: { api_key: value }, token });
      if (state.token !== token) return;
      modelCatalog = null;
      input.value = "";
      describe("stored_key");
      feedback.textContent="已切换到 Gemini API Key，下次调用生效。";
    } catch (error) {
      feedback.textContent = ({
        invalid_api_key: "请输入不含空格的有效 API Key。",
        api_key_save_failed: "无法保存 API Key，请检查 chatd 对数据目录的写权限。",
      })[error.code] || error.message;
    } finally {
      input.disabled = false;
      save.disabled = !input.value.trim();
    }
  });
  save.disabled = true;
  input.addEventListener("input", () => { save.disabled = !input.value.trim(); });
  choices.append(label,googleAccountLogin(token, choices, () => {
    updating = true;
    modelCatalog = null;
    input.value="";
    save.disabled=true;
    describe("stored_account");
    feedback.textContent="Google 账号登录成功。";
  }), labeledControl("或使用 Gemini API Key", input), save);
  root.append(choices,feedback);
  return root;
}

const agyLoginErrors = {
  agy_missing: "chatd 找不到 agy。请先安装 Antigravity CLI。",
  agy_login_in_progress: "已有登录正在进行。请完成授权，或等链接过期后重试。",
  agy_login_link_missing: "agy 没有提供授权链接。请确认当前版本支持终端授权。",
  agy_login_link_timeout: "等待授权链接超时。请检查 agy 和 Google 的网络连接。",
  agy_login_terminal: "chatd 无法为 agy 打开登录终端。",
  agy_login_storage: "无法保存登录状态。请检查 chatd 对数据目录的权限。",
  agy_login_expired: "授权链接已过期，请重新生成。",
  agy_login_rejected: "agy 未接受此授权码，请重新生成链接并复制新的授权码。",
  agy_login_finish_timeout: "等待 Google 验证超时，请重新登录。",
  invalid_agy_login_code: "请粘贴 Google 页面显示的授权码。",
};

function googleAccountLogin(token, choices, updated) {
  const path = "/models/google-acp/login";
  const content = el("div", "account-login");
  const flow = el("div", "account-login");
  const status = el("p", "operation-status");
  status.setAttribute("role", "status");
  const start = button("使用 Google 账号登录", "secondary small", async () => {
    start.disabled = true;
    status.textContent = "正在向 agy 请求授权链接…";
    try {
      const { data } = await request(path, { method: "POST", body: {}, token });
      const cancel = () => request(path,{method:"DELETE",body:{id:data.id},token,keepalive:true});
      if (state.token !== token || !content.isConnected || !choices.open || state.view!=="settings") {
        await cancel();
        start.disabled=false;
        status.textContent="";
        return;
      }
      function folded() { if (!choices.open) stopLogin(); }
      function detach() {
        choices.removeEventListener("toggle",folded);
        closeGoogleLogin=undefined;
      }
      async function stopLogin() {
        detach();
        flow.replaceChildren();
        try {
          const result=await cancel();
          status.textContent = result.data.cancelled ? "已取消登录，可以重新获取链接。" : "本次登录已结束或正在退出，请稍后重试。";
        } catch(error) { status.textContent = error.message; }
        start.disabled=false;
      }
      closeGoogleLogin=stopLogin;
      choices.addEventListener("toggle",folded);
      const stop = button("取消登录", "secondary small", stopLogin);
      const link = el("a", "button secondary small", "打开 Google 授权页");
      link.href = data.url;
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      const input = el("input", "field-input");
      input.type = "password";
      input.autocomplete = "off";
      input.maxLength = 1024;
      input.spellcheck = false;
      const finish = button("完成账号登录", "primary small", async () => {
        const code = input.value.trim();
        if (!code) return;
        input.value = "";
        detach();
        stop.disabled = input.disabled = finish.disabled = true;
        status.textContent = "正在向 Google 验证授权码…";
        try {
          await request(path + "/complete", { method: "POST", body: { id: data.id, code }, token });
          if (token !== state.token || !content.isConnected) return;
          updated();
          status.textContent = "账号登录成功，可以刷新模型列表。";
        } catch (error) {
          await cancel().catch(() => {});
          status.textContent = agyLoginErrors[error.code] || error.message;
        } finally {
          flow.replaceChildren();
          start.disabled = false;
        }
      });
      finish.disabled = true;
      input.addEventListener("input", () => { finish.disabled = !input.value.trim(); });
      flow.append(link, labeledControl("Google 一次性授权码", input), finish, stop);
      status.textContent = "在 Google 页面授权后，把显示的一次性授权码贴回来。链接五分钟内有效。";
    } catch (error) {
      status.textContent = agyLoginErrors[error.code] || error.message;
      start.disabled = false;
    }
  });
  content.append(start, status, flow);
  return content;
}

function bindGooglePicker(control, input, disabled) {
  input.placeholder = "auto 或模型 ID";
  const list = el("select", "field-input");
  list.setAttribute("aria-label", "可用 Antigravity 模型");
  list.disabled = disabled;
  list.addEventListener("change", () => {
    if (!list.value) return;
    input.value = list.value;
    input.dispatchEvent(new Event("input"));
  });
  input.addEventListener("input", () => { list.value = input.value; });
  const status = el("small", "operation-status");
  function fill() {
    list.replaceChildren();
    appendOption(list, "", "选择可用模型…");
    for (const item of [{ id: "auto", label: "沿用 Antigravity 默认模型" }, ...(modelCatalog || [])]) {
      appendOption(list, item.id, item.label);
    }
    list.value = input.value;
  }
  const refresh = button("刷新可用模型", "secondary small", async () => {
    refresh.disabled = true;
    status.textContent = "正在查询 Antigravity…";
    const token = state.token;
    try {
      const { data } = await request("/models/google-acp");
      if (token !== state.token) return;
      modelCatalog = data.items;
      fill();
      status.textContent = "已从 Antigravity 读取 " + data.items.length + " 个模型";
      input.focus();
    } catch (error) {
      status.textContent = labels[error.code] || error.message;
    } finally {
      refresh.disabled = false;
    }
  });
  const receiveOnly = button("仅接收事件", "secondary small", () => {
    input.value = "";
    input.dispatchEvent(new Event("input"));
  });
  receiveOnly.disabled = disabled;
  fill();
  control.append(list, refresh, receiveOnly, status);
}

function bindThinkingLevels(control, input) {
  const path = "model.acp_thinking_level";
  const status = el("small", "operation-status");
  status.setAttribute("role", "status");
  let version = 0;
  function fill(items, queried) {
    const value = draftValue(path);
    input.replaceChildren();
    appendOption(input, "null", "沿用模型默认值");
    for (const item of items) appendOption(input, JSON.stringify(item.id), item.label);
    if (value && !items.some(item => item.id === value)) {
      appendOption(input, JSON.stringify(value), value + (queried ? "（当前模型未提供）" : ""));
    }
    input.value = JSON.stringify(value);
  }
  const refresh = button("查询可用档位", "secondary small", async () => {
    const query = ++version, token = state.token;
    const model = draftValue("model.name");
    refresh.disabled = true;
    status.textContent = "正在查询 " + model + "…";
    const current = () => query === version && input.isConnected && token === state.token;
    try {
      const { data } = await request("/models/google-acp/thinking-levels?model=" + encodeURIComponent(model));
      if (!current()) return;
      fill(data.items, true);
      const currentLabel = data.items.find(item => item.id === data.current)?.label || data.current;
      status.textContent = data.items.length ? (currentLabel ? "模型默认档位 · " + currentLabel : "")
        : "这个模型或 agy 版本未提供可调档位。";
    } catch (error) {
      if (current()) status.textContent = labels[error.code] || error.message;
    } finally {
      if (current()) refresh.disabled = false;
    }
  });
  function reset() {
    version++;
    fill([], false);
    const model = draftValue("model.name");
    refresh.disabled = !model || state.invalid.has("model.name");
    status.textContent = refresh.disabled ? "请先选择有效的 Antigravity 模型。" : "";
  }
  input.addEventListener("modelchange", reset);
  reset();
  control.append(refresh, status);
}

function selectControl(title, options, value, change) {
  const select = el("select", "field-input");
  select.setAttribute("aria-label", title);
  for (const [id, label] of options) appendOption(select, id, label);
  select.value = value ?? "";
  select.addEventListener("change", () => change(select.value));
  return select;
}

function scopeKey(item) {
  return JSON.stringify([item.client_id, item.account, item.conversation]);
}

function scopes() {
  if (!scopeRequest) {
    scopeRequest = request("/memory/scopes").then(({ data }) => data).catch((error) => {
      scopeRequest = null;
      throw error;
    });
  }
  return scopeRequest;
}

function scopeControls(page, selected, change, known = []) {
  const root = el("span", "scope-controls");
  let entries = [...new Map([...page.items, ...known].map(item => [scopeKey(item), item])).values()];
  function draw() {
    const platforms = new Map(entries.map(item => [item.client_id, item.platform]));
    if (selected.client_id && !platforms.has(selected.client_id)) platforms.set(selected.client_id, selected.client_id);
    const platform = selectControl("平台", [["", "所有平台"], ...platforms], selected.client_id,
      client_id => change(client_id ? { client_id } : {}));
    const platformEntries = entries.filter(item => !selected.client_id || item.client_id === selected.client_id);
    const accounts = [...new Set(platformEntries.map(item => item.account))];
    if (selected.account && !accounts.includes(selected.account)) accounts.push(selected.account);
    const account = selectControl("账号", [["", "所有账号"], ...accounts.map(value => [value, value])],
      selected.account, account => change({ client_id: selected.client_id, account }));
    const rooms = platformEntries.filter(item => !selected.account || item.account === selected.account);
    const current = selected.conversation ? scopeKey(selected) : "";
    const choices = rooms.map(item => [scopeKey(item), [item.title || item.conversation,
      !selected.client_id && item.platform, !selected.account && item.account].filter(Boolean).join(" · ")]);
    if (current && !choices.some(([id]) => id === current)) choices.push([current, selected.conversation]);
    const room = selectControl("会话", [["", "所有会话"], ...choices], current, value => {
      const [client_id, account, conversation] = value ? JSON.parse(value) : [selected.client_id, selected.account];
      change({ client_id, account, conversation });
    });
    root.replaceChildren(platform, account, room);
    if (page.next_cursor) {
      const more = button("更多会话", "secondary small", async () => {
        const token = state.token;
        more.disabled = true;
        try {
          const { data } = await request("/memory/scopes?cursor=" + page.next_cursor, { token });
          if (state.token !== token || !root.isConnected) return;
          entries = [...new Map([...entries, ...data.items].map(item => [scopeKey(item), item])).values()];
          page = { items: entries, next_cursor: data.next_cursor };
          scopeRequest = Promise.resolve(page);
          draw();
        } catch (error) {
          if (state.token === token && root.isConnected) {
            more.disabled = false;
            setNotice(error.message, "danger");
          }
        }
      });
      root.append(more);
    }
  }
  draw();
  return root;
}

function params(values) {
  return new URLSearchParams(Object.entries(values).filter(([, value]) => value !== "" && value != null));
}

async function showTurnScopes() {
  const token = state.token;
  try {
    const page = await scopes();
    if (state.view !== "turns" || token !== state.token) return;
    $("turn-scopes").replaceChildren(scopeControls(page, { ...state.turnFilters, conversation: state.turnFilters.room }, scope => {
      state.turnFilters = { ...state.turnFilters, client_id: scope.client_id, account: scope.account, room: scope.conversation };
      showTurnScopes();
      loadTurns();
    }));
    if (state.turnFilters.since) $("turn-scopes").append(button("清除时间筛选", "secondary small", () => {
      delete state.turnFilters.since;
      delete state.turnFilters.until;
      showTurnScopes();
      loadTurns();
    }));
  } catch (error) {
    if (state.view === "turns" && token === state.token) setNotice(error.message, "danger");
  }
}

function inspectActivity(room, point, bucket, range) {
  state.turnFilters = { client_id: room.client_id, account: room.account, room: room.conversation,
    since: point?.start_ms ?? range.since, until: point ? point.start_ms + bucket : range.until };
  state.selectedTurn = null;
  location.hash = "turns";
}

function zonedTime(ms, options) {
  const zone = state.config?.timezone_effective;
  try {
    return new Intl.DateTimeFormat("zh-CN", { ...options, timeZone: zone }).format(ms);
  } catch {
    return new Intl.DateTimeFormat("zh-CN", options).format(ms);
  }
}

function renderChart(points, selected, change) {
  const canvas = el("canvas", "activity-chart");
  canvas.width = 960;
  canvas.height = 235;
  canvas.setAttribute("aria-hidden", "true");
  const style = getComputedStyle(document.documentElement);
  const context = canvas.getContext("2d");
  const plot = { x: 48, y: 17, width: 888, height: 187 };
  const peak = Math.max(1, ...points.flatMap(p => [p.received, p.sent]));
  const maximum = peak < 5 ? peak : Math.ceil(peak / 4) * 4;
  const x = index => plot.x + index * plot.width / (points.length - 1);
  const y = count => plot.y + (1 - count / maximum) * plot.height;
  context.font = "15px system-ui";
  const ticks = Math.min(maximum, 4);
  for (let i = 0; i <= ticks; i++) {
    const count = Math.round(i * maximum / ticks);
    context.strokeStyle = style.getPropertyValue("--border");
    context.beginPath();
    context.moveTo(plot.x, y(count));
    context.lineTo(plot.x + plot.width, y(count));
    context.stroke();
    context.fillStyle = style.getPropertyValue("--muted");
    context.textAlign = "right";
    context.fillText(count, plot.x - 8, y(count) + 5);
  }
  if (selected != null) {
    context.fillStyle = style.getPropertyValue("--accent-tint");
    context.fillRect(x(selected) - 10, plot.y, 20, plot.height);
  }
  for (const [key, variable] of [["received", "--chart-received"], ["sent", "--chart-sent"]]) {
    context.strokeStyle = style.getPropertyValue(variable).trim();
    context.lineJoin = "round";
    context.lineWidth = 3;
    context.beginPath();
    points.forEach((point, index) => context.lineTo(x(index), y(point[key])));
    context.stroke();
    context.lineTo(x(points.length-1), y(0));
    context.lineTo(x(0), y(0));
    const shade = context.createLinearGradient(0, plot.y, 0, y(0));
    shade.addColorStop(0, context.strokeStyle + "38");
    shade.addColorStop(1, context.strokeStyle + "00");
    context.fillStyle = shade;
    context.fill();
    if (selected != null && points[selected]) {
      context.fillStyle = context.strokeStyle;
      context.beginPath();
      context.arc(x(selected), y(points[selected][key]), 4, 0, Math.PI * 2);
      context.fill();
    }
  }
  context.fillStyle = style.getPropertyValue("--muted");
  context.textAlign = "center";
  const dates = points.length !== 24;
  for (const i of [0, Math.floor(points.length / 3), Math.floor(points.length * 2 / 3), points.length - 1]) {
    context.fillText(zonedTime(points[i].start_ms, dates ? { month: "numeric", day: "numeric" } :
      { hour: "2-digit", minute: "2-digit" }), x(i), 228);
  }
  function pointAt(event) {
    const bounds = canvas.getBoundingClientRect();
    const index = Math.round(((event.clientX - bounds.left) / bounds.width * canvas.width - plot.x) /
      plot.width * (points.length - 1));
    return index;
  }
  canvas.addEventListener("pointermove", event => {
    const point = points[pointAt(event)];
    canvas.title = point ? zonedTime(point.start_ms, dates ? {month:"numeric", day:"numeric"} : {hour:"2-digit",minute:"2-digit"}) +
      " · 收到 " + point.received + " · 发出 " + point.sent : "";
  });
  canvas.addEventListener("click", event => {
    const index = pointAt(event);
    if (points[index]) change(index);
  });
  return canvas;
}

async function showOverview() {
  const token = state.token;
  const version = ++overviewVersion;
  const view = $("overview-view");
  const focused = view.contains(document.activeElement) ? document.activeElement.getAttribute("aria-label") : null;
  if (!view.childElementCount) view.append(el("p", "card timeline-empty", "正在读取聊天活动…"));
  const [overview, activity, catalog] = await Promise.allSettled([
    Promise.all([request("/status"), request("/adapters")]),
    request("/activity?" + params(activityQuery)),
    scopes(),
  ]);
  if (version !== overviewVersion || token !== state.token || state.view !== "overview") return;
  const panel = el("section", "card operation-panel");
  const title = el("div", "operation-heading");
  const filters = el("div", "operation-filters");
  title.append(el("h2", "", "聊天趋势"), filters);
  const days = selectControl("时间范围", [["1", "最近 24 小时"], ["7", "最近 7 天"], ["30", "最近 30 天"]],
    activityQuery.days, value => {
      activityQuery = { ...activityQuery, days: Number(value), slot: undefined, until: undefined };
      showOverview();
    });
  filters.append(days);
  const stats = el("div", "stats");
  if (overview.status === "fulfilled") {
    const [{ data: status }, { data: adapters }] = overview.value;
    const budget = status.budget;
    for (const [label, count, symbol] of [["待处理事件", status.unread_count, "inbox"],
      ["待发送 / 等待确认", status.queued_actions + " / " + status.in_flight_actions, "send"],
      ["今日模型调用", budget.used + " / " + budget.limit, "spark"], ["在线适配器", adapters.items.length, "network"]]) {
      const card = el("section", "card stat");
      card.append(el("p", "", label), el("strong", "", count));
      card.firstChild.prepend(icon(symbol));
      if (label === "今日模型调用") card.append(el("small", "", `主动 ${budget.proactive_used} / ${budget.proactive_limit} · 其中巡检 ${budget.observation_used} / ${budget.observation_limit}`));
      stats.append(card);
    }
    const names = adapters.items.map(item => item.label || item.id);
    if (names.length) stats.lastElementChild.append(el("small", "", names.join(" · ")));
  } else stats.append(el("p", "operation-status", "运行状态暂时无法读取。"));
  panel.append(title);
  if (activity.status === "rejected") {
    panel.append(el("p", "timeline-empty", activity.reason.message));
  } else {
    const { data } = activity.value;
    const { points, conversations, bucket_ms } = data;
    const change = slot => {
      activityQuery = { ...activityQuery, until: slot === undefined ? undefined : data.until, slot };
      showOverview();
    };
    if (catalog.status === "fulfilled") filters.append(scopeControls(catalog.value, activityQuery, scope => {
      activityQuery = { ...activityQuery, client_id: null, account: null, conversation: null, ...scope };
      showOverview();
    }, conversations));
    const point = points[activityQuery.slot];
    const totals = points.reduce((sum, p) => [sum[0] + p.received, sum[1] + p.sent], [0, 0]);
    const legend = el("div", "chart-legend");
    legend.append(el("span", "received", "收件 " + (point?.received ?? totals[0])),
      el("span", "sent", "已确认发出 " + (point?.sent ?? totals[1])));
    const timeOptions = points.length === 30 && bucket_ms > 21600000 ? { month: "numeric", day: "numeric" } :
      { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" };
    const interval = selectControl("查看时段", [["", "全部时段"], ...points.map((item, index) =>
      [String(index), zonedTime(item.start_ms, timeOptions) + " · 收 " + item.received + " / 发 " + item.sent])],
      activityQuery.slot, value => change(value === "" ? undefined : Number(value)));
    legend.append(interval);
    panel.append(legend, renderChart(points, activityQuery.slot, change));
    const list = el("section", "card operation-panel");
    list.append(el("h2", "", point ? "该时段的会话" : "活跃会话"));
    for (const room of conversations) {
      const row = button("", "activity-room", () => inspectActivity(room, point, bucket_ms, data));
      const name = el("span");
      name.append(el("strong", "", room.title), el("small", "", [room.platform, room.account].join(" · ")));
      row.append(name, el("span", "room-counts", "收 " + room.received + " · 发 " + room.sent), icon("chevron"));
      list.append(row);
    }
    if (!conversations.length) list.append(el("p", "timeline-empty", "这个范围内没有聊天消息。"));
    view.replaceChildren(stats, panel, list);
    if (focused) view.querySelector('[aria-label="' + CSS.escape(focused) + '"]')?.focus({ preventScroll: true });
    return;
  }
  view.replaceChildren(stats, panel);
}

const logNames = {
  "turn.completed": "对话回合结束",
  "contact.claimed": "开始考虑主动联系",
  "follow_up.claimed": "开始处理到期约定",
  "contact.silent": "主动联系 · 这次选择沉默",
  "contact.action_recorded": "主动联系 · 消息已排队",
  "contact.incomplete": "主动联系 · 模型输出不完整",
  "contact.invalid_contact_reply": "主动联系 · 发送格式不符合要求",
  "contact.provider_failed": "主动联系 · 模型请求失败",
  "contact.superseded": "主动联系 · 情况变化，已取消",
  "contact.memory_source_invalid": "主动联系 · 记忆来源已失效",
  "model.acp_thinking_level_unavailable": "所选思考强度不可用，已沿用模型当前档位",
  "image.edited": "已按参考图生成并另存图片",
  "image.generated": "图像已生成并保存",
  "image.generation_failed": "Antigravity 绘图失败",
  "adapter.connected": "适配器已连接", "action.dispatched": "已向平台派发动作", "turn.finished": "回合结束",
  "turn.failed": "回合处理失败", "model.configuration_failed": "模型配置无法使用", "config.effective": "配置已生效",
  "config.rejected": "配置加载失败", "config.reloaded": "配置已重载", "admin.config.patch": "管理台保存了配置",
  "media.requested": "已向平台请求媒体", "memory.maintenance_failed": "记忆整理失败",
  "outbox.failed": "出站任务失败", "file.upload_completed": "文件上传完成",
};

async function showLogs() {
  clearInterval(logTimer);
  const version = ++logsVersion;
  const token = state.token;
  const root = $("logs-view");
  const current = () => state.token === token && state.view === "logs" && logsVersion === version;
  const panel = el("section", "card operation-panel");
  const form = el("form", "operation-filters");
  const input = (title, name, type = "search") => {
    const field = el("input", "field-input");
    field.type = type;
    field.placeholder = title;
    field.setAttribute("aria-label", title);
    field.value = logQuery[name] || "";
    field.maxLength = 128;
    return field;
  };
  const level = selectControl("日志级别", [["", "所有级别"], ...["ERROR", "WARN", "INFO", "DEBUG", "TRACE"].map(v => [v, v])],
    logQuery.level, () => {});
  const module = input("模块", "module");
  const keyword = input("事件关键词", "query");
  const since = input("起始时间", "since", "datetime-local");
  const until = input("结束时间", "until", "datetime-local");
  const submit = el("button", "button primary", "筛选");
  form.append(level, module, keyword, labeledControl("从", since), labeledControl("到", until), submit);
  form.addEventListener("submit", event => {
    event.preventDefault();
    logQuery = { ...logQuery, level: level.value, module: module.value.trim(), query: keyword.value.trim(), since: since.value, until: until.value };
    showLogs();
  });
  const alert = el("p", "operation-status", "正在读取日志…");
  alert.setAttribute("role", "status");
  const list = el("div", "log-list");
  let cursor, newest, busy = false;
  const more = button("加载更早", "secondary small", () => load(true));
  more.hidden = true;
  const follow = el("input");
  follow.type = "checkbox";
  const pollLogs = async () => {
    if (!current() || !follow.checked) return;
    try {
      const { data } = await request("/logs?" + query());
      if (current() && follow.checked && data.items.length && JSON.stringify(data.items[0]) !== newest) {
        if (window.scrollY < 25 && !document.activeElement?.closest(".log-list")) {
          await load();
        } else {
          alert.replaceChildren(button("有新记录，查看最新", "secondary small", () => load()));
        }
      }
    } catch (error) {
      if (current()) alert.textContent = error.message;
    } finally {
      if (current() && follow.checked) logTimer = setTimeout(pollLogs, 5000);
    }
  };
  follow.addEventListener("change", () => {
    clearTimeout(logTimer);
    if (follow.checked) logTimer = setTimeout(pollLogs, 5000);
  });
  const followLabel = el("label", "check");
  followLabel.append(follow, "跟随最新日志");
  panel.append(form, followLabel, alert, list, more);
  scopes().then(page => {
    if (current()) form.prepend(scopeControls(page, logQuery, scope => {
      logQuery = { ...logQuery, client_id: scope.client_id, account: scope.account, conversation: scope.conversation };
      showLogs();
    }));
  }).catch(() => {});

  root.replaceChildren(panel);
  const query = (cursor) => params({ ...logQuery, cursor,
    since: logQuery.since ? new Date(logQuery.since).toISOString() : undefined,
    until: logQuery.until ? new Date(logQuery.until).toISOString() : undefined });
  async function load(append = false) {
    if (busy) return;
    busy = more.disabled = true;
    try {
      const { data } = await request("/logs?" + query(append ? cursor : undefined));
      if (!current()) return;
      if (!append) {
        list.replaceChildren();
        newest = JSON.stringify(data.items[0]);
      }
      for (const item of data.items) {
        const row = el("div", "log-row");
        const tone = item.level === "ERROR" ? "danger" : item.level === "WARN" ? "warn" : "neutral";
        row.append(el("time", "", zonedTime(Date.parse(item.time), { dateStyle: "short", timeStyle: "medium" })),
          el("span", "badge " + tone, item.level), el("strong", "", logNames[item.event] || item.event),
          el("small", "", item.context ? [item.context.platform, item.context.title || item.context.conversation].join(" · ") : item.module));
        if (item.links.turn_id || item.links.event_seq || item.context?.event_seq) row.append(button("查看回合", "secondary small", () => {
          state.jumpTurn = item.links.turn_id;
          state.jumpEvent = item.links.event_seq || (!item.links.turn_id && item.context?.event_seq);
          location.hash = "turns";
        }));
        list.append(row);
      }
      cursor = data.next_cursor;
      more.hidden = !cursor;
      alert.textContent = list.childElementCount ? "" : cursor ? "这批没有匹配日志，可继续向前查找。" : "没有匹配的日志。";
    } catch (error) {
      if (current()) alert.textContent = error.message;
    } finally {
      busy = more.disabled = false;
    }
  }
  return load();
}

resetOperations();
window.addEventListener("console-theme", () => {
  if (state.view === "overview" && state.config) showOverview();
});
