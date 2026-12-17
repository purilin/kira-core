"use strict";

// This dialog owns its drafts. Never mix adapter fields with the daemon's settings.
const adapterEditor = (() => {
  let current;
  const reload = {hot:"实时生效", reconnect:"重连后生效", restart:"重启适配器后生效"};
  const text = value => {
    if (typeof value === "boolean") return value ? "开启" : "关闭";
    if (Array.isArray(value)) return value.length + " 项";
    return String(value) || "空";
  };
  const display = (f,v) => f.choices?.find(c=>c.value === v)?.label ?? text(v);
  const same = (a,b) => JSON.stringify(a) === JSON.stringify(b);
  const initial = f => f.choices?.[0].value ?? (f.type === "boolean" ? false :
    ["number","integer"].includes(f.type) ? Math.min(f.max ?? Infinity, Math.max(0, f.min ?? -Infinity)) : "");

  function inputFor(field, value, label, change) {
    const input = el(field.choices ? "select" : field.multiline ? "textarea" : "input", "field-input");
    input.setAttribute("aria-label", label);
    input.autocomplete = "off";
    if (field.choices) {
      for (const choice of field.choices) input.add(new Option(choice.label, choice.value));
    } else if (field.type === "boolean") {
      input.type = "checkbox";
      input.className = "ac-switch";
      input.setAttribute("role","switch");
      input.checked = value;
    } else if (["integer","number"].includes(field.type)) {
      input.type = "number";
      input.required = true;
      input.step = field.type === "integer" ? "1" : "any";
      if (field.min != null) input.min = field.min;
      if (field.max != null) input.max = field.max;
    } else if (field.type === "secret") {
      input.type = "password";
      input.autocomplete = "new-password";
      input.placeholder = field.configured ? "已设置 · 输入新值替换" : "尚未设置";
    }
    if (field.type !== "boolean") input.value = value ?? "";
    input.oninput = () => change(input.type === "checkbox" ? input.checked :
      input.type === "number" ? input.valueAsNumber : input.value);
    return input;
  }

  function collection(field, value, change) {
    const box = el("div", "ac-collection");
    const rows = structuredClone(value);
    const table = field.type === "table";
    const columns = table ? field.columns : [{title:field.title, type:"string"}];
    function draw() {
      box.replaceChildren();
      rows.forEach((entry, index) => {
        const row = el("div","ac-row");
        for (const column of columns) {
          const cell = el("label");
          if (table) cell.append(el("small","",column.title));
          cell.append(inputFor(column, table ? entry[column.key] : entry, column.title+" "+(index+1), v => {
            if (table) entry[column.key] = v;
            else rows[index] = v;
            change(rows);
          }));
          row.append(cell);
        }
        if (!field.read_only) row.append(button("移除", "small secondary", () => {
          rows.splice(index,1); change(rows); draw();
        }));
        box.append(row);
      });
      if (!rows.length) box.append(el("small","", "暂无条目"));
      if (rows.length < 64 && !field.read_only) box.append(button(table ? "添加一行" : "添加一项","secondary small",() => {
        rows.push(table ? Object.fromEntries(columns.map(c => [c.key,initial(c)])) : "");
        change(rows); draw();
        box.querySelectorAll(".ac-row")[rows.length - 1]?.querySelector("input, select")?.focus();
      }));
    }
    draw();
    return box;
  }

  function open(item) {
    if (current) return;
    const dialog = el("dialog","ac-dialog");
    dialog.setAttribute("aria-label", item.label+" 的平台配置");
    const title = el("div","ac-title");
    const main = el("div");
    main.append(el("small","","平台配置"), el("h2","",item.label));
    const close = button("关闭","secondary",leave);
    title.append(main,close);
    const toolbar = el("div","ac-tools");
    const scope = el("select","field-input");
    scope.setAttribute("aria-label","配置范围");
    const targets = [];
    if (item.adapter_config.scopes.includes("instance")) targets.push(null);
    targets.push(...(item.adapter_config.accounts || []));
    targets.forEach((id,i) => scope.add(new Option(id === null ? "整个适配器" : "账号 · "+id, String(i))));
    const search = el("input","field-input");
    search.type = "search";
    search.placeholder = "搜索配置名称、说明或键";
    search.setAttribute("aria-label","搜索平台配置");
    toolbar.append(scope,search);
    const notice = el("div","ac-notice");
    notice.setAttribute("role","status");
    const body = el("div","ac-content");
    const footer = el("footer","ac-footer");
    const summary = el("span");
    const refresh = button("重新读取","secondary",() => { if (canLeave()) read(); });
    const save = button("保存修改","primary",submit);
    footer.append(summary,refresh,save);
    dialog.append(title,toolbar,notice,body,footer);
    const draft = new Map();
    const rows = new Map();
    const fields = new Map();
    let selected = 0, etag, busy = false, uncertain = false;
    function canLeave() {
      return !busy && (!draft.size || confirm("当前配置还有未保存的改动，确定放弃吗？"));
    }
    function leave() { if (canLeave()) reset(); }
    current = {dialog, canLeave, dirty:() => draft.size || busy};
    dialog.oncancel = event => {event.preventDefault(); leave();};
    document.body.append(dialog);
    dialog.showModal();

    function endpoint() {
      const account = targets[selected];
      return "/adapters/"+encodeURIComponent(item.id)+"/config"+(account === null ? "" : "?account="+encodeURIComponent(account));
    }
    function tell(message, error=false) {
      notice.hidden = !message;
      notice.textContent = message;
      notice.classList.toggle("ac-error",error);
    }
    const get = key => draft.has(key) ? draft.get(key) : fields.get(key)?.value;
    const visible = f => !f.show_if || get(f.show_if.path) === f.show_if.equals;
    function update() {
      const query = search.value.trim().toLowerCase();
      let count = 0;
      for (const [key,row] of rows) {
        const f = fields.get(key);
        row.hidden = !visible(f) || !row.dataset.search.includes(query);
        row.classList.toggle("ac-edited", draft.has(key));
        if (!row.hidden) count++;
      }
      for (const group of body.querySelectorAll("section")) group.hidden = !group.querySelector(".ac-field:not([hidden])");
      const noMatch = body.querySelector(".ac-empty");
      if (noMatch) noMatch.hidden = count > 0;
      const pending = [...draft.keys()].map(k=>fields.get(k));
      const mixed = pending.length > 1 && pending.some(f=>f.type === "secret");
      summary.textContent = mixed ? "密钥需要单独保存" : pending.length ? pending.length+" 项改动 · "+[...new Set(pending.map(f=>reload[f.reload]))].join(" / ") : "";
      save.disabled = busy || !etag || uncertain || !draft.size || mixed;
      scope.disabled = refresh.disabled = close.disabled = busy;
      body.inert = busy;
    }
    function fieldRow(f, group) {
      const row = el("div","ac-field");
      const wide = ["array","table"].includes(f.type) || f.multiline;
      if (wide) row.classList.add("ac-wide");
      row.dataset.search = [group.title, f.path, f.title, f.description].join(" ").toLowerCase();
      rows.set(f.path,row);
      const info = el("div","ac-info");
      const heading = el("div","ac-name");
      heading.append(el("strong","",f.title),el("span","badge neutral",reload[f.reload]));
      if (f.read_only) heading.append(el("span","badge neutral","只读"));
      info.append(heading);
      if (f.description) info.append(el("p","",f.description));
      if (f.min != null || f.max != null) {
        const range = f.min != null && f.max != null ? f.min+" – "+f.max :
          f.min != null ? "最小 "+f.min : "最大 "+f.max;
        info.append(el("p","",range+(f.unit ?? "")));
      }
      info.append(el("small","",f.path));
      if (f.active_value !== undefined && !same(f.value,f.active_value)) {
        info.append(el("p","ac-pending","当前生效 · "+display(f,f.active_value)));
      }
      const controls = el("fieldset","ac-control");
      controls.disabled = !!f.read_only;
      function change(value) {
        if (same(value,f.value) || (f.type === "secret" && !value)) draft.delete(f.path);
        else draft.set(f.path,value);
        for (const [key,other] of fields) {
          if (other.show_if?.path === f.path && !visible(other) && draft.delete(key)) {
            const oldRow = rows.get(key);
            const replacement = fieldRow(other,group);
            replacement.dataset.search = oldRow.dataset.search;
            oldRow.replaceWith(replacement);
            tell("已取消隐藏项「"+other.title+"」的未保存修改。");
          }
        }
        update();
      }
      const value = get(f.path);
      if (["array","table"].includes(f.type)) controls.append(collection(f,value,change));
      else controls.append(inputFor(f,value,f.title,change));
      if (f.unit) controls.append(el("small","",f.unit));
      if (f.default !== undefined && !f.read_only) {
        controls.append(button("恢复默认 · "+display(f,f.default),"small ac-default",()=>{
          change(structuredClone(f.default));
          row.replaceWith(fieldRow(f,group));
          update();
        }));
      }
      row.append(info,controls);
      return row;
    }
    async function read(message="") {
      busy = true; uncertain = false; etag = null;
      draft.clear(); fields.clear(); rows.clear();
      body.replaceChildren(); search.value = "";
      tell("正在读取适配器配置…"); update();
      try {
        const response = await request(endpoint());
        if (!dialog.isConnected) return;
        for (const group of response.data.groups) {
          for (const field of group.fields) fields.set(field.path,field);
        }
        for (const group of response.data.groups) {
          const card = el("section","card");
          const head = el("div","ac-group");
          head.append(el("h3","",group.title));
          if (group.description) head.append(el("p","",group.description));
          card.append(head);
          for (const f of group.fields) card.append(fieldRow(f,group));
          body.append(card);
        }
        body.append(el("p","ac-empty","没有匹配的配置项"));
        etag = response.etag;
        tell(message);
      } catch (e) {
        tell((message ? "已保存，暂时无法确认生效。":"")+e.message,true);
      } finally { busy = false; update(); }
    }
    async function submit() {
      if (save.disabled) return;
      const invalid = [...body.querySelectorAll("input:invalid,select:invalid,textarea:invalid")].find(el => !el.closest("[hidden]"));
      if (invalid) {
        search.value=""; update();
        invalid.reportValidity();
        return;
      }
      const changes = [...draft].map(([key,v])=>{
        const f=fields.get(key);
        return f.title+" · "+(f.type==="secret" ? "替换密钥" : display(f,f.value)+" → "+display(f,v));
      });
      if (!confirm("保存到 "+item.label+" / "+scope.selectedOptions[0].text+"？\n\n"+changes.join("\n"))) return;
      busy = true; update(); tell("正在保存…");
      try {
        await request(endpoint(),{method:"PATCH",etag,body:Object.fromEntries(draft)});
        if (dialog.isConnected) await read("已保存并重新读取配置。");
      } catch (e) {
        uncertain = !e.code || ["adapter_save_unknown","stale_config"].includes(e.code);
        tell(e.code === "stale_config" ? "配置或连接已变更，草稿仍在。请对照最新配置后再修改。" :
          e.code ? e.message : "保存结果未知，请重新读取核实。",true);
        if (e.code === "stale_config") {
          try {
            const fresh = await request(endpoint());
            if (!dialog.isConnected) return;
            for (const f of fresh.data.groups.flatMap(g=>g.fields)) {
              const info = rows.get(f.path)?.querySelector(".ac-info");
              if (!info) continue;
              info.querySelector(".ac-conflict")?.remove();
              if (draft.has(f.path) && f.type !== "secret") info.append(el("p","ac-pending ac-conflict","最新保存值 · "+display(f,f.value)));
            }
          } catch { /* Keep the original draft and conflict notice. */ }
        }
      } finally { busy = false; update(); }
    }
    scope.onchange = () => {
      if (!canLeave()) {scope.value = String(selected);return;}
      selected = scope.selectedIndex;
      read();
    };
    search.oninput = update;
    read();
  }
  function reset() {
    if (!current) return;
    current.dialog.close();
    current.dialog.remove();
    current = null;
  }
  window.addEventListener("beforeunload",event=>{ if (current?.dirty()) event.preventDefault(); });
  return {open, reset, canLeave:()=>!current || current.canLeave()};
})();
