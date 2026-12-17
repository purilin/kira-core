"use strict";

function expressionCard(title, content) {
  const card = el("section","card");
  const head = el("div","panel-heading");
  head.append(el("h2","",title));
  card.append(head,content);
  return card;
}

function expressionInput(hint, name, type="text") {
  const input = el("input","field-input");
  input.placeholder = hint;
  input.type = type;
  input.autocomplete = "off";
  input.setAttribute("aria-label",name);
  return input;
}

function expressionError(error) {
  return ({
    tts_disabled:"请先启用语音并保存设置。",tts_busy:"正在合成其他语音，稍后再试。",
    tts_timeout:"合成超时，请检查网络或调整超时。",tts_budget_exhausted:"今日合成次数已用完。",
    tts_key_missing:"请先保存当前服务的密钥。",tts_voice_missing:"请先填写 ElevenLabs 音色 ID。",
    tts_unauthorized:"服务拒绝了此密钥，请检查授权。",tts_rate_limited:"服务额度不足或请求过于频繁。",
    tts_bad_request:"请检查合成地址、音色与模型。",tts_invalid_audio:"未收到有效的 MP3 音频。",
    tts_connection_failed:"未能连接合成服务。",tts_too_large:"音频超过 5 MB，请缩短文本。",
    tts_invalid_text:"试听文本为空、过长或包含不支持的字符。",read_only:"当前令牌为只读权限，无法修改或试听。",
    stale_config:"服务已变更，请刷新后重试。",invalid_api_key:"密钥格式不正确。",
    workspace_disabled:"请先启用工作区。",file_unavailable:"无法读取此文件，请检查工作区路径和大小。",
    invalid_sticker:"请选择有效的 PNG、JPEG 或 WebP 图片。",invalid_description:"请填写 1 到 96 字的单行说明。"
  })[error.code] || error.message;
}

// Use the running service binding for both credential updates and previews.
// A settings draft must never redirect a key or silently change its recipient.
function speechControls(settings) {
  const box = el("div","speech-controls"+(settings ? " expression-body" : ""));
  const line = el("div","speech-status","正在读取语音服务…");
  const status = el("p","expression-note");
  status.setAttribute("role","status");
  const text = el("textarea","field-input");
  text.setAttribute("aria-label","试听文本");
  text.rows = 2;
  text.maxLength = 500;
  text.value = "你好呀，今天也想听听你的故事。";
  const key = expressionInput("输入新密钥","语音 API Key","password");
  const save = button("保存密钥","secondary small",()=>storeKey(false));
  const clear = button("清除","secondary small",()=>storeKey(true));
  const preview = button("合成试听","primary small",play);
  preview.prepend(icon("sound"));
  const audio = el("audio");
  audio.controls = true;
  audio.hidden = true;
  let active, busy = false;
  const canWrite = Boolean(state.config?.can_write);
  const row = el("div","expression-row");
  row.append(key,save,clear);
  box.append(line);
  if (settings && canWrite) box.append(row);
  if (canWrite) box.append(text,preview,status,audio);
  else box.append(status);
  const reset = () => {
    if (audio.src) URL.revokeObjectURL(audio.src);
    audio.removeAttribute("src");
    audio.hidden = true;
  };
  const watcher = new MutationObserver(() => {
    if (!box.isConnected) { reset(); watcher.disconnect(); }
  });
  watcher.observe($(settings ? "settings-content" : "chat-speech"),{childList:true});

  function reflect() {
    const dirty = settings && [...state.draft.keys()].some(k=>k.startsWith("tts."));
    key.disabled = busy || dirty || !active;
    save.disabled = busy || dirty || !active || !key.value.trim();
    clear.hidden = active?.source !== "stored_key";
    clear.disabled = busy || dirty;
    preview.disabled = busy || dirty || !active?.ready || active.used >= active.limit || !text.value.trim();
    if (!active) return;
    const provider = {fish_audio:"Fish Audio",openai:"OpenAI 兼容",elevenlabs:"ElevenLabs"}[active.provider];
    key.placeholder=active.source==="missing" ? "输入新密钥" : "仅更换时填写新密钥";
    const url = settings && active.provider === "openai" && state.config.effective["tts.base_url"];
    line.replaceChildren(provider+" · ",credentialBadge(active.source)," · 今日已用 "+active.used+" / "+active.limit+(url ? " · "+url : ""));
    preview.title = dirty ? "请先保存语音设置" : "";
  }
  async function reload() {
    const {data} = await request("/tts");
    active = data;
    reflect();
  }
  async function storeKey(remove) {
    if (remove && !confirm("删除当前服务在本机保存的语音密钥？")) return;
    busy = true;
    reflect();
    try {
      const {data} = await request("/tts",{method:"PUT",body:{binding:active.binding,api_key:remove ? "" : key.value.trim()}});
      key.value = "";
      active = data;
      status.textContent = remove ? "已清除本机密钥。" : "密钥已保存。";
    } catch(error) { status.textContent = expressionError(error); }
    finally { busy = false; reflect(); }
  }
  async function play() {
    busy = true;
    reset();
    reflect();
    status.textContent = "正在合成…";
    try {
      const response = await fetch("/admin/v1/tts/preview",{method:"POST",cache:"no-store",redirect:"error",
        headers:{Authorization:"Bearer "+state.token,"Content-Type":"application/json"},
        body:JSON.stringify({binding:active.binding,text:text.value.trim()})});
      if (!response.ok) {
        let problem = {};
        try { problem = await response.json(); } catch {}
        throw {code:problem.error?.code,message:"合成失败，请检查服务设置。"};
      }
      const blob = await response.blob();
      if (!box.isConnected) return;
      audio.src = URL.createObjectURL(blob);
      audio.hidden = false;
      status.textContent = "试听已就绪。";
    } catch(error) { status.textContent = expressionError(error); }
    finally {
      busy = false;
      if (box.isConnected) await reload().catch(reflect);
    }
  }
  box.addEventListener("draftchange", () => {
    reflect();
    status.textContent = [...state.draft.keys()].some(k=>k.startsWith("tts.")) ? "请先保存语音设置。" : "";
  });
  key.oninput = text.oninput = reflect;
  reflect();
  reload().then(()=>{
    if (!state.config || !box.isConnected) return;
    status.textContent = settings && [...state.draft.keys()].some(k=>k.startsWith("tts.")) ? "请先保存语音设置。"
      : active.limit > 0 && active.used >= active.limit ? "今日合成次数已用完。"
      : !state.config.effective["tts.enabled"] ? "语音回复已关闭。请先开启并保存配置。"
      : !active.limit ? "每日合成次数为 0，当前暂停合成。"
      : active.source==="missing" ? "请先在「语音与表情」中保存密钥。"
      : !active.ready ? "请检查音色 ID 和语音服务设置。"
      : canWrite ? "试听消耗一次合成额度，不写入聊天记录。" : "当前为只读令牌，无法保存密钥或合成试听。";
  }).catch(error=>{ line.textContent = expressionError(error); });
  return box;
}

function stickerLibrary() {
  const box = el("div","expression-body");
  const path = expressionInput("工作区路径，如 stickers/cat.webp","图片路径");
  const description = expressionInput("用途，如 困猫 · 熬夜、晚安","表情说明");
  description.maxLength = 96;
  const note = el("p","expression-note");
  note.setAttribute("role","status");
  const list = el("div","sticker-list");
  const next = button("加载更多","secondary small",()=>load(before));
  const canWrite = Boolean(state.config?.can_write);
  let before, loadVersion = 0;
  const row = el("div","expression-row");
  const add = button("共享收藏","secondary small",async()=>{
    if (!path.value.trim() || !description.value.trim()) {
      note.textContent = "请填写图片路径与用途。";
      return;
    }
    add.disabled = true;
    try {
      await request("/stickers",{method:"POST",body:{path:path.value.trim(),description:description.value.trim()}});
      path.value = description.value = "";
      await load();
    } catch(error) { note.textContent = expressionError(error); }
    finally { add.disabled = false; }
  });
  row.append(path,description,add);
  next.hidden = true;
  box.append(el("p","expression-note","手动导入会开放给所有支持表情的会话。聊天中收藏的图片仅用于原会话。移除收藏会保留原文件。"),...(canWrite?[row]:[]),note,list,next);
  async function load(cursor) {
    const version = ++loadVersion;
    next.disabled = true;
    try {
      const {data} = await request("/stickers"+(cursor ? "?before="+cursor : ""));
      if (version !== loadVersion || !box.isConnected) return;
      if (!cursor) list.replaceChildren();
      for (const item of data.items) {
        const entry = el("div","expression-row");
        const labels = el("div");
        const scope = item.shared ? "全部会话" : [item.client_id,item.account,item.conversation].join(" / ");
        labels.append(el("strong","",item.description),el("p","expression-note",scope+" · 已用 "+item.uses+" 次 · "+item.path));
        if (canWrite) {
          const remove = button("移除","secondary small",async()=>{
            if (!confirm("移除收藏「"+item.description+"」？原文件将保留。")) return;
            remove.disabled = true;
            try { await request("/stickers/"+item.id,{method:"DELETE"}); await load(); }
            catch(error) { remove.disabled = false; note.textContent = expressionError(error); }
          });
          entry.append(labels,remove);
        } else {
          entry.append(labels);
        }
        list.append(entry);
        before = item.id;
      }
      note.textContent = list.childElementCount ? "" : "还没有收藏。可从工作区导入已有的表情包。";
      next.hidden = data.items.length < 40;
    } catch(error) { if (version === loadVersion && box.isConnected) note.textContent = expressionError(error); }
    finally { if (version === loadVersion && box.isConnected) next.disabled = false; }
  }
  load();
  return box;
}
