"use strict";

// Per-tab adapter, per-room drafts. The server's receipts are authoritative.
const chatPanel = (() => {
  const input = $("chat-input");
  const scroll = $("chat-scroll");
  const panel = $("chat-layout");
  const narrow = matchMedia("(max-width: 1080px)");
  const deliveries = {
    interactive:"等待短暂停顿，连续发言可能合并处理。",
    immediate:"立即唤醒，跳过合批和回复节奏。",
    wake:"唤醒休眠中的会话，保留正常合批。",
    background:"交给注意力调度，可能暂时不读。"
  };
  const effects = {
    hello:"声明适配器能力",hello_ack:"已协商能力",receipt:"已收件",event:"发送事件",
    "authz.check":"检查权限","authz.changed":"更新角色","authz.result":"权限判定",
    "media.request":"请求媒体","media.begin":"开始传输","media.end":"结束传输","media.error":"媒体不可用",
    result:"动作回执",processing:"正在处理",error:"网关拒绝"
  };
  const urls = new Set();
  const pending = new Map();
  const roomState = () => ({actor:"me",delivery:"interactive",messages:[],draft:""});
  let adapter, rooms, current, tipTimer;
  const room = () => rooms[current];
  const displayName = actor => actor === "assistant" ? "Kira" : adapter.people[actor]?.name || actor;
  const stamp = time => zonedTime(time,{hour:"2-digit",minute:"2-digit"});
  function tip(message) {
    clearTimeout(tipTimer);
    $("chat-tip").textContent = message;
    $("chat-tip").hidden = !message;
    if (message) tipTimer = setTimeout(() => tip(""),6000);
  }
  function connection(status,reason) {
    const control = $("chat-connection");
    control.dataset.status = status;
    control.disabled = status === "connecting";
    control.textContent = status === "ready" ? (room().processing ? "正在处理…" : "在线") :
      status === "connecting" ? "连接中…" : "已断开 · 点击重连";
    control.title = status === "ready" ? "断开网页适配器" : "连接网页适配器";
    if (status === "closed") {
      for (const r of Object.values(rooms)) r.processing = false;
      for (const {message} of pending.values()) Object.assign(message,{changing:false, status:"未收到回执"});
      pending.clear();
      draw();
    }
    if (reason) tip(reason);
    updateComposer();
  }
  function trace(direction, frame) {
    const row = el("details","chat-frame");
    const head = el("summary");
    let label = effects[frame.type] || frame.type;
    if (frame.type === "action") label = frame.tool;
    if (frame.type === "processing" && !frame.active) label = "处理结束";
    if (frame.type === "receipt") label += " #" + frame.seq;
    if (frame.type === "event") label = WebAdapter.rooms[frame.conversation]+" · "+frame.kind;
    if (frame.type === "authz.result") label = frame.allowed ? "已授权" : "拒绝授权";
    if (frame.type === "result") label = frame.ok ? (frame.data?.message_id ? "已送达" : "已执行") : "执行失败";
    head.append(el("span",direction,direction === "in" ? "↓" : "↑"),el("strong","",label),el("time","",stamp(Date.now())));
    row.append(head);
    const preview = JSON.stringify(frame,(key,value) => key === "download_path" ? "[已隐藏]" : value,2);
    row.append(el("pre","",preview.length > 5000 ? preview.slice(0,5000)+"…" : preview));
    const list = $("chat-frames");
    list.prepend(row);
    if (list.childElementCount > 60) list.lastChild.remove();
    $("chat-count").textContent = list.childElementCount;
  }
  function event(frame) {
    if (frame.type === "processing") {
      const r = rooms[frame.conversation];
      if (!r) return;
      clearTimeout(r.timer);
      r.processing = frame.active;
      if (frame.active) r.timer = setTimeout(() => {
        r.processing = false;
        if (r === room() && adapter.ready) connection("ready");
      },frame.ttl_ms);
      if (r === room()) connection("ready");
      return;
    }
    if (frame.type === "error") tip("网关拒绝了请求 · " + frame.code);
    const entry = pending.get(frame.external_event_id);
    if (!entry || !["receipt","error"].includes(frame.type)) return;
    pending.delete(frame.external_event_id);
    const {message,r,change} = entry;
    message.changing = false;
    message.status = frame.type === "error" ? "被拒绝" : "已收件";
    if (frame.seq) {
      message.seq = frame.seq;
      if (change?.removed && message.file) {
        for (const [ref,item] of adapter.files) if (item.id === message.id) adapter.files.delete(ref);
        if (message.url) {
          URL.revokeObjectURL(message.url);
          urls.delete(message.url);
        }
        message.file = null;
      }
      if (change) Object.assign(message,change);
      if (!change && r.delivery !== "background") track(r,message);
    }
    if (room() === r) draw(false,false,change ? null : message);
  }
  // Only follow the latest submission per room. No continuous status polling.
  function track(r,message) {
    clearTimeout(r.poll);
    const seq = message.seq;
    const follow = async attempt => {
      if (rooms?.[current] !== r || state.view !== "chat" || message.seq !== seq) return;
      try {
        const {data} = await request("/events/"+seq);
        if (rooms?.[current] !== r || message.seq !== seq) return;
        if (data.turn_id) {
          const turn = (await request("/turns/"+data.turn_id)).data;
          if (rooms?.[current] !== r || message.seq !== seq) return;
          message.status = outcomes[turn.outcome] || "已处理";
          draw(false,false,message);
          if (!["waiting","waiting_for_actions"].includes(turn.outcome)) return;
        }
        if (attempt < 4) r.poll = setTimeout(() => follow(attempt+1), 1500 * 2**attempt);
      } catch { /* The receipt remains a link to the event inspector. */ }
    };
    r.poll = setTimeout(() => follow(0),1400);
  }
  function deliver(id,message) {
    const r = rooms[id];
    if (r.messages.some(m=>m.id === message.id)) return;
    r.messages.push(message);
    if (current === id && state.view === "chat") draw(message.actor !== "assistant", true);
    else {
      $("chat-alert").hidden = state.view === "chat";
      $("chat-"+id).classList.add("unread");
    }
  }
  function react(id,messageId,emoji) {
    const message = rooms[id].messages.find(m=>m.id === messageId && !m.removed);
    if (!message) return false;
    message.emoji = emoji;
    if (current === id) draw(false,false,message);
    return true;
  }
  async function history(older=false) {
    const r = room();
    if (r.loading) return;
    const top = scroll.scrollHeight;
    const existing = new Set(r.messages);
    const id = current;
    r.loading = true;
    $("chat-older").disabled = true;
    try {
      const {data} = await request("/chat/history?room="+id+(older ? "&before="+encodeURIComponent(r.cursor) : ""));
      if (rooms?.[id] !== r) return;
      const previous = new Map(r.messages.map(m=>[m.id,m]));
      const records = data.entries.reverse().map(item => {
        const eventId = item.external_event_id || item.id;
        const known = previous.get(eventId);
        const seq = item.id.startsWith("event_") ? Number(item.id.slice(6)) : null;
        if (known) {
          if (seq) known.seq = seq;
          if (seq && (known.status === "未收到回执" || !known.status)) known.status = "已收件";
          return known;
        }
        return {id:eventId,actor:item.actor,time:item.time_ms,seq,kind:item.kind,history:true,historyTruncated:item.text_truncated,
          text:item.text + (item.text_truncated ? "…" : ""), attachments:item.attachments,
          media:item.delivered?.message, original:item.edited_from, reply:item.reply_to || item.delivered?.message?.reply_to};
      });
      if (older) r.messages.unshift(...records.filter(m=>!previous.has(m.id)));
      else {
        const live = r.messages.filter(m => {
          if (records.includes(m)) return false;
          if (!existing.has(m)) return true;
          // File upload actions do not have text history entries.
          return m.actor === "assistant" ? !!m.file : !m.history && !m.seq;
        });
        r.messages = records.concat(live).sort((a,b)=>a.time-b.time);
      }
      r.loaded = true;
      r.cursor = data.next_before;
      if (id === current) {
        draw(!older);
        if (older) scroll.scrollTop += scroll.scrollHeight - top;
      }
    } catch (error) {
      if (rooms?.[current] === r) tip(error.message);
    } finally {
      r.loading = false;
      if (rooms?.[current] === r) $("chat-older").disabled = false;
    }
  }
  function avatar(actor) {
    if (actor === "assistant") return document.querySelector(".chat-top svg").cloneNode(true);
    const node = el("span","chat-avatar person-"+actor);
    node.setAttribute("aria-hidden","true");
    node.append(actor === "me" ? icon("user") : displayName(actor).slice(0,1));
    return node;
  }
  function mini(name,title,click) {
    const control = button("","small",click);
    control.replaceChildren(icon(name));
    control.title = title;
    control.setAttribute("aria-label",title);
    return control;
  }
  function fileLink(message) {
    const {file} = message;
    if (!message.url) {
      message.url = URL.createObjectURL(file);
      urls.add(message.url);
    }
    if (file.type === "audio/mpeg" && message.actor === "assistant") {
      const player = el("audio","chat-voice");
      player.controls = true;
      player.preload = "metadata";
      player.src = message.url;
      return player;
    }
    const link = el("a","chat-download");
    link.href = message.url;
    link.download = file.name;
    if (imageType(file)) {
      const img = el("img");
      img.src = message.url;
      img.alt = file.name;
      link.append(img);
    }
    link.append(icon("paperclip"),el("span","",file.name));
    return link;
  }
  function bubble(m) {
    const mine = m.actor === "me";
    const row = el("article","chat-row"+(mine ? " mine" : ""));
    const body = el("div","chat-body");
    const meta = el("div","chat-meta");
    meta.append(el("strong","",displayName(m.actor)),el("time","",stamp(m.time)));
    meta.lastChild.title = formatTime(m.time);
    const content = el("div","chat-bubble");
    if (m.removed) content.append(el("em","","已撤回"));
    else {
      if (m.reply) {
        const target = room().messages.find(t=>t.id === m.reply || t.original === m.reply);
        content.append(el("blockquote","",target && !target.removed ? displayName(target.actor)+" · "+excerpt(target) : "引用消息"));
      }
      if (m.kind === "interaction") content.append(icon("wave")," 拍了拍 Kira");
      if (!m.file && (m.media?.sticker || m.media?.voice))
        content.append(el("small","past-media",m.media.sticker ? "表情 #"+m.media.sticker.id : "语音转写"));
      if (m.text) content.append(el("span","",m.text));
      if (m.file) content.append(fileLink(m));
      else for (const a of m.attachments || []) content.append(el("div","","附件 · "+(a.name || a.type)+"（原件已过期）"));
      if (m.emoji) content.append(el("span","reaction",m.emoji));
    }
    body.append(meta,content);
    const bar = el("div","chat-actions");
    if (m.seq) {
      const inspect = button((m.status || "已收件")+" #"+m.seq,"small",()=>{
        state.jumpEvent = m.seq;
        location.hash = "turns";
      });
      inspect.title = "查看入站事件和回合";
      bar.append(inspect);
    } else if (m.status) bar.append(m.status);
    if (!m.removed && !m.changing && (m.seq || m.actor === "assistant")) {
      bar.append(mini("reply","引用",()=>composeTarget("reply",m)));
      if (m.actor === room().actor) {
        if (m.text && !m.file && !m.attachments?.length && !m.historyTruncated) bar.append(mini("edit","编辑",()=>composeTarget("edit",m)));
        bar.append(mini("undo","撤回",()=>changeMessage(m)));
      }
    }
    body.append(bar);
    row.append(avatar(m.actor),body);
    m.row = row;
    return row;
  }
  function excerpt(m) { return (m.text || m.file?.name || "互动").slice(0,64); }
  function draw(force=false,arrival=false,changed=null) {
    const r = room();
    const bottom = scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 60;
    $("chat-welcome").hidden = !!r.messages.length || !r.loaded;
    $("chat-older").hidden = !r.cursor;
    const list = $("chat-messages");
    // Keep existing image elements, focus and screen reader history on receipts.
    if (arrival) list.append(bubble(r.messages.at(-1)));
    else if (changed?.row?.parentNode === list) changed.row.replaceWith(bubble(changed));
    else list.replaceChildren(...r.messages.map(bubble));
    if (force || bottom) goBottom();
    else if (arrival) $("chat-new").hidden = false;
  }
  function goBottom() {
    scroll.scrollTop = scroll.scrollHeight;
    $("chat-new").hidden = true;
  }
  function changeMessage(m,text) {
    if (m.changing) return;
    if (!text && !confirm("确定撤回这条消息？已经送达的回复仍会保留。")) return;
    const kind = text ? "message.edit" : m.kind === "interaction" ? "interaction.cancel" : "message.retract";
    const event = adapter.publish(current,m.actor,kind,text ? {text,reply_to:m.reply} : {},"interactive",m.original || m.id);
    if (!event) return tip("请先连接适配器");
    const change = text ? {text,original:m.original || m.id,id:event.external_event_id} : {removed:true};
    m.changing = true;
    pending.set(event.external_event_id,{message:m,r:room(),change});
    m.status = text ? "编辑中" : "撤回中";
    clearTarget();
    draw(false,false,m);
  }
  function composeTarget(mode,message) {
    const r = room();
    if (r.edit) clearTarget();
    if (mode === "edit") {
      r.saved = input.value;
      input.value = message.text;
      r.reply = null;
    }
    r[mode] = message;
    updateComposer();
    input.focus();
  }
  function clearTarget() {
    const r = room();
    if (r.edit) input.value = r.saved;
    r.reply = r.edit = null;
    updateComposer();
  }
  function updateComposer() {
    const r = room();
    const context = $("chat-context");
    context.replaceChildren();
    const target = r.edit || r.reply;
    if (target) context.append(el("span","",(r.edit ? "编辑 · " : "引用 · ")+excerpt(target)),mini("close","取消",clearTarget));
    if (r.file && !r.edit) context.append(el("span","",r.file.name),mini("close","移除附件",()=>{r.file=null; updateComposer();}));
    if (r.file && !r.edit && imageType(r.file)) {
      const label = el("label","collect-image");
      const toggle = el("input");
      toggle.type = "checkbox";
      toggle.checked = !!r.collect;
      toggle.onchange = () => { r.collect = toggle.checked; };
      label.append(toggle,"允许收藏为表情");
      context.append(label);
    }
    context.hidden = !context.childElementCount;
    $("chat-mention").hidden = current !== "group" || !!r.edit;
    $("chat-mention").setAttribute("aria-pressed",String(!!r.mention));
    $("chat-send").disabled = !adapter.ready || (!input.value.trim() && (r.edit || !r.file));
    $("chat-poke").disabled = !adapter.ready || !!r.edit;
    $("chat-image").disabled = $("chat-file").disabled = !!r.edit;
    input.style.height = "auto";
    input.style.height = Math.min(140,input.scrollHeight)+"px";
  }
  const imageType = file => ["image/png","image/jpeg","image/webp"].includes(file.type);
  function attach(file) {
    if (!file || room().edit) return;
    const limits = adapter.limits;
    const max = imageType(file) ? limits?.max_image_bytes : limits?.max_attachment_bytes;
    if (!max) return tip("尚未协商附件传输，请检查连接。");
    if (!file.size || file.size > max) return tip("请选择非空文件，最大 "+max/1048576+" MB。");
    room().collect = false;
    room().file = file;
    updateComposer();
    input.focus();
  }
  function send(poke=false) {
    const r = room();
    const collect = !poke && !r.edit && r.file && r.collect && imageType(r.file);
    const text = input.value.trim() || (collect ? "请把这张表情包收藏起来，合适时可以用。" : "");
    if (r.edit) return text && changeMessage(r.edit,text);
    const file = !poke && r.file;
    if (!poke && !text && !file) return;
    if (file && [...adapter.files.values()].reduce((v,item)=>v+item.file.size,0) + file.size > 64*1048576)
      return tip("本页附件已达 64 MB，请刷新后再发送。旧附件原件将失效。");
    const mention = !poke && r.mention;
    const parts = [];
    if (mention) parts.push({type:"mention",actor:"kira",name:"Kira"});
    if (text) parts.push({type:"text",text});
    if (file) parts.push({type:imageType(file) ? "image" : "file", name:file.name, mime:file.type || "application/octet-stream",
      media_ref:crypto.randomUUID(),size_bytes:file.size,...(collect ? {sticker:true} : {})});
    const content = poke ? {type:"poke",label:"拍一拍",summary:"拍了拍 Kira"} :
      {text:(mention ? "@Kira " : "")+text,parts,reply_to:r.reply?.id};
    const delivery = mention && r.delivery !== "immediate" ? "wake" : r.delivery;
    const event = adapter.publish(current,r.actor,poke ? "interaction" : "message",content,delivery,undefined,file,r.voice && !$("chat-voice").disabled);
    if (!event) return tip("请先连接适配器");
    const message = {id:event.external_event_id,actor:r.actor,time:event.sent_at_ms,kind:event.kind,text:content.text,
      reply:content.reply_to,file,status:"发送中"};
    pending.set(message.id,{message,r});
    deliver(current,message);
    if (!poke) {
      input.value = "";
      r.mention = false;
      r.file = r.reply = null;
      updateComposer();
    }
    input.focus();
  }
  function scene() {
    const r = room();
    $("chat-actors").replaceChildren(...adapter.members(current).map(actor=>{
      const control = button(displayName(actor),"",()=>{
        if (r.edit) clearTarget();
        r.actor = actor;
        scene();
        draw();
      });
      control.prepend(avatar(actor));
      control.setAttribute("aria-pressed",String(r.actor === actor));
      return control;
    }));
    const role = adapter.people[r.actor].role;
    $("chat-role").value = role;
    $("chat-role-info").textContent = role === "admin" ? "同账号生效。宿主仍按内部工具权限校验。" :
      role === "guest" ? "可聊天和查看成员，不能取附件或添加表情。" : "可使用表情和附件。宿主工具另按配置授权。";
    const enabled = state.config.effective["tts.enabled"];
    $("chat-voice").disabled = !enabled;
    $("chat-voice").checked = !!r.voice && enabled;
    $("chat-voice-info").textContent = enabled ? "本会话的短回复优先朗读，需满足角色与额度要求。" : "可在配置的「语音与表情」中启用。";
    $("chat-delivery").value = r.delivery;
    $("chat-delivery-info").textContent = deliveries[r.delivery];
    const model = state.config.effective?.["model.name"];
    $("chat-model").textContent = model || "未配置模型";
    input.placeholder = current === "direct" ? "给 Kira 发消息…" : "以「"+displayName(r.actor)+"」发言…";
  }
  function selectRoom(id) {
    if (current) room().draft = input.value;
    current = id;
    const r = room();
    for (const key of Object.keys(rooms)) $("chat-"+key).setAttribute("aria-pressed",String(id === key));
    $("chat-"+id).classList.remove("unread");
    $("chat-title").textContent = id === "direct" ? "Kira" : WebAdapter.rooms[id];
    $("chat-older").disabled = !!r.loading;
    input.value = r.draft;
    scene();
    updateComposer();
    draw(true);
    if (adapter.ready) connection("ready");
    if (!r.loaded) history();
    if (!narrow.matches) input.focus();
  }
  function showSide(open) {
    $("chat-side").hidden = !open;
    $("chat-panel-toggle").setAttribute("aria-expanded",String(open));
  }
  function showTrace(active) {
    $("chat-scene-tab").setAttribute("aria-pressed",String(!active));
    $("chat-trace-tab").setAttribute("aria-pressed",String(active));
    $("chat-scene").hidden = active;
    $("chat-trace").hidden = !active;
  }
  $("chat-scene-tab").onclick = () => showTrace(false);
  $("chat-trace-tab").onclick = () => showTrace(true);
  $("chat-panel-toggle").onclick = () => showSide($("chat-side").hidden);
  narrow.addEventListener("change",()=>showSide(!narrow.matches));
  $("chat-connection").onclick = () => {
    if (!adapter.ready) return adapter.connect();
    adapter.close();
    connection("closed");
  };
  $("chat-model").onclick = () => {
    state.group = "model";
    $("settings-search").value = "";
    $("modified-only").checked = false;
  };
  $("chat-voice").onchange = () => { room().voice = $("chat-voice").checked; };
  $("chat-preview").ontoggle = () => {
    if ($("chat-preview").open) $("chat-speech").replaceChildren(speechControls(false));
    else $("chat-speech").replaceChildren();
  };
  $("chat-role").onchange = event => { adapter.setRole(room().actor,event.target.value); scene(); };
  $("chat-delivery").onchange = event => { room().delivery = event.target.value; scene(); };
  $("chat-direct").onclick = () => selectRoom("direct");
  $("chat-group").onclick = () => selectRoom("group");
  $("chat-older").onclick = () => history(true);
  $("chat-new").onclick = goBottom;
  scroll.onscroll = () => {
    if (scroll.scrollHeight-scroll.scrollTop-scroll.clientHeight < 60) $("chat-new").hidden = true;
  };
  $("chat-mention").onclick = () => {room().mention = !room().mention; updateComposer(); input.focus();};
  $("chat-send").onclick = () => send();
  $("chat-poke").onclick = () => send(true);
  for (const mode of ["image","file"]) $("chat-"+mode).onclick = () => {
    const picker = $("chat-picker");
    picker.accept = mode === "image" ? "image/png,image/jpeg,image/webp" : "";
    picker.value = "";
    picker.click();
  };
  $("chat-picker").onchange = event => attach(event.target.files[0]);
  input.oninput = updateComposer;
  input.onkeydown = event => {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); send(); }
    if (event.key === "Escape") clearTarget();
  };
  input.onpaste = event => {
    if (event.clipboardData.files.length) {
      event.preventDefault();
      attach(event.clipboardData.files[0]);
    }
  };
  panel.ondragover = event => event.preventDefault();
  panel.ondrop = event => {event.preventDefault(); attach(event.dataTransfer.files[0]);};
  panel.addEventListener("click", event => {
    const prompt = event.target.closest("[data-prompt]");
    if (prompt) {
      clearTarget();
      input.value = prompt.dataset.prompt;
      updateComposer();
      if (narrow.matches) showSide(false);
      input.focus();
    } else if (narrow.matches && !event.target.closest("#chat-side,#chat-panel-toggle")) showSide(false);
  });
  panel.addEventListener("keydown", event => {
    if (narrow.matches && event.key === "Escape") showSide(false);
  });

  function reset() {
    $("chat-preview").open = false;
    $("chat-speech").replaceChildren();
    adapter?.close();
    for (const r of Object.values(rooms || {})) {
      clearTimeout(r.timer);
      clearTimeout(r.poll);
    }
    for (const url of urls) URL.revokeObjectURL(url);
    urls.clear();
    pending.clear();
    current = rooms = adapter = null;
    input.placeholder = "给 Kira 发消息…";
    for (const id of ["chat-messages","chat-frames","chat-context","chat-actors","chat-model"]) $(id).replaceChildren();
    $("chat-alert").hidden = true;
    $("chat-count").textContent = "0";
    for (const id of ["chat-direct","chat-group"]) $(id).classList.remove("unread");
    $("chat-picker").value = input.value = "";
    tip("");
  }
  function open() {
    panel.hidden = !state.config.can_write;
    $("chat-readonly").hidden = !panel.hidden;
    if (panel.hidden) return;
    $("chat-alert").hidden = true;
    $("chat-preview").open = false;
    if (adapter) return selectRoom(current);
    adapter = new WebAdapter({trace,connection,react,deliver,event});
    rooms = {direct:roomState(),group:roomState()};
    showSide(!narrow.matches);
    showTrace(false);
    selectRoom("direct");
    adapter.connect();
  }
  return {open,reset,refresh:()=>adapter && history()};
})();
