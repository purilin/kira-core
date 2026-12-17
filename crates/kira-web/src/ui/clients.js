"use strict";

const clientPanel = (() => {
  const root = $("clients-view");
  const dialog = el("dialog", "client-dialog");
  dialog.setAttribute("aria-labelledby", "client-dialog-title");
  document.body.append(dialog);
  let version = 0;
  let busy = false;
  dialog.oncancel = event => { if (busy) event.preventDefault(); };
  dialog.onclose = () => dialog.replaceChildren();

  function reset() {
    adapterEditor.reset();
    version++;
    dialog.close();
    dialog.replaceChildren();
    root.replaceChildren();
  }
  window.addEventListener("pagehide", reset);
  window.addEventListener("pageshow", event => {
    if (event.persisted && state.config && state.view === "clients") load();
  });

  function copyRow(label, value) {
    const row = el("div", "client-copy");
    const code = el("code", "", value);
    let resetTimer;
    const copy = button("复制", "secondary small", async () => {
      clearTimeout(resetTimer);
      if (await copyText(value)) {
        copy.replaceChildren(icon("check"), "已复制");
        resetTimer = setTimeout(() => copy.replaceChildren(icon("copy"), "复制"), 1800);
      } else {
        window.getSelection()?.selectAllChildren(code);
        copy.textContent = "请手动复制";
        resetTimer = setTimeout(() => copy.replaceChildren(icon("copy"), "复制"), 3000);
      }
    });
    copy.prepend(icon("copy"));
    copy.setAttribute("aria-label", "复制" + label);
    row.append(code, copy);
    return row;
  }

  function title(text) {
    const h = el("h2", "", text);
    h.id = "client-dialog-title";
    return h;
  }

  async function watchConnection(id, status) {
    // Only check while this one-time receipt is open. Never store the token here.
    for (let attempt = 0; attempt < 20; attempt++) {
      await new Promise(resolve => setTimeout(resolve, 3000));
      if (!status.isConnected || !dialog.open) return;
      try {
        const {data} = await request("/adapters");
        if (!status.isConnected || !dialog.open) return;
        const session = data.items.find(entry => entry.id === id);
        if (!session) continue;
        status.className = "badge good";
        status.textContent = "连接成功 · " + session.account_count + " 个账号";
        load();
        return;
      } catch {
        break;
      }
    }
    status.textContent = "可关闭窗口，稍后刷新列表查看连接状态";
  }

  function receipt(label, url, secret, id) {
    const done = button("已保存，关闭", "primary", () => dialog.close());
    const actions = el("div", "dialog-actions");
    const status = el("span", "badge neutral", "正在等待适配器连接…");
    status.setAttribute("role", "status");
    actions.append(status, done);
    dialog.replaceChildren(title(label + " · 接入信息"),
      el("p", "", "令牌只显示这一次。请保存到适配器的密钥设置里，丢失后可更换令牌。"),
      el("strong", "", "WebSocket 地址"), copyRow("连接地址", url),
      el("strong", "", "适配器令牌"), copyRow("令牌", secret),
      el("p", "", "握手时用 Authorization: Bearer <令牌>。请勿把令牌放进网址或聊天消息。"),
      actions);
    done.focus();
    watchConnection(id, status);
  }

  function edit(url, mode, item) {
    const create = mode === "issue";
    const revoke = mode === "revoke";
    const action = create ? "创建令牌" : revoke ? "撤销接入" : "更换令牌";
    const form = el("form");
    const input = el("input", "field-input");
    if (create) {
      const label = el("label", "", "适配器名称");
      input.id = label.htmlFor = "client-label";
      input.placeholder = "例如  家里的聊天助手";
      input.autocomplete = "off";
      input.maxLength = 80;
      input.required = true;
      form.append(title("接入新平台"), el("p", "", "用容易辨认的名称区分不同适配器。一个适配器可连接多个账号。"), label, input);
    } else {
      form.append(title(action + " · " + item.label), el("p", "", revoke
        ? "将断开连接并删除该适配器的接入身份和相关工具授权。重新创建同名适配器也不会恢复原身份。仅需新令牌时请选择更换令牌。"
        : "旧令牌会立即失效，现有连接将断开。客户端 ID 和授权会保留，请用新令牌重新连接。"));
    }
    const cancel = button("取消", "secondary", () => dialog.close());
    const submit = el("button", "button " + (revoke ? "client-danger" : "primary"), action);
    submit.type = "submit";
    const error = el("p", "dialog-error");
    error.setAttribute("role", "alert");
    const actions = el("div", "dialog-actions");
    actions.append(cancel, submit);
    form.append(error, actions);
    form.onsubmit = async event => {
      event.preventDefault();
      if (busy) return;
      if (create && !input.value.trim()) {
        error.textContent = "请填写适配器名称。";
        return;
      }
      busy = submit.disabled = cancel.disabled = input.disabled = true;
      const path = create ? "" : "/" + encodeURIComponent(item.id) + (revoke ? "" : "/rotate");
      try {
        const {data} = await request("/clients" + path, {
          method: revoke ? "DELETE" : "POST", body: create ? {label:input.value.trim()} : undefined,
        });
        if (!dialog.open || !form.isConnected) return;
        if (revoke) {
          dialog.close();
          setNotice("已撤销接入。");
        } else {
          receipt(create ? data.label : item.label, url, data.token, data.id);
        }
        load();
      } catch (e) {
        error.textContent = e.message;
      } finally {
        busy = submit.disabled = cancel.disabled = input.disabled = false;
      }
    };
    dialog.replaceChildren(form);
    dialog.showModal();
    (create ? input : cancel).focus();
  }

  function render({url, items}) {
    const gateway = el("section", "card client-gateway");
    const mark = el("span", "client-mark");
    mark.append(icon("network"));
    const info = el("div");
    info.append(el("h2", "", "WebSocket 网关"), copyRow("网关地址", url),
      el("p", "", "此地址用于同机接入。跨设备请使用可访问的 WSS 地址。管理台登录令牌不能用来连接平台。"));
    gateway.append(mark, info);

    const list = el("section", "card");
    const heading = el("div", "panel-heading");
    heading.append(el("h2", "", "外部适配器 · " + items.length));
    if (state.config.can_write) {
      const add = button("接入新平台", "primary", () => edit(url, "issue"));
      add.prepend(icon("key"));
      heading.append(add);
    } else heading.append(el("span", "badge neutral", "只读"));
    list.append(heading);
    if (!items.length) list.append(el("p", "client-empty", state.config.can_write
      ? "还没有外部适配器。创建令牌后，把连接地址和令牌填入适配器即可。"
      : "还没有外部适配器。请使用可写的管理令牌创建接入。"));
    for (const item of items) {
      const row = el("article", "client-row");
      const detail = el("div");
      const name = el("div", "client-name");
      name.append(el("strong", "", item.label), el("span", "badge " + (item.online ? "good" : "neutral"),
        item.online ? "在线 · " + item.account_count + " 个账号" : "离线"));
      const identity = copyRow("客户端 ID", item.id);
      identity.prepend(el("small", "", "客户端 ID"));
      detail.append(name, identity);
      row.append(detail);
      if (state.config.can_write) {
        const controls = el("div", "client-actions");
        const configurable = item.adapter_config && (item.adapter_config.scopes.includes("instance") || item.adapter_config.accounts?.length);
        const editConfig = button("配置", configurable ? "primary" : "secondary", () => adapterEditor.open(item));
        editConfig.prepend(icon("sliders"));
        if (!configurable) {
          editConfig.disabled = true;
          detail.append(el("small", "ac-unavailable", !item.online ? "上线后可检查配置能力" : "适配器未开放配置，请检查 adapter_config 声明"));
        }
        controls.append(editConfig, button("更换令牌", "secondary", () => edit(url, "rotate", item)),
          button("撤销", "secondary client-remove", () => edit(url, "revoke", item)));
        row.append(controls);
      }
      if (!state.config.can_write) detail.append(el("small", "ac-unavailable", "使用可写管理令牌查看配置"));
      list.append(row);
    }
    root.replaceChildren(gateway, list);
  }

  async function load() {
    const turn = ++version;
    try {
      const {data} = await request("/clients");
      if (turn === version && state.config && state.view === "clients") render(data);
    } catch (e) {
      if (turn === version) setNotice(e.message, "danger");
    }
  }
  return {load, reset};
})();
