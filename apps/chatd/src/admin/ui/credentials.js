"use strict";

// Report the credential source separately from the result of a remote call.
function credentialBadge(source) {
  const labels={
    stored_key:["good","已保存密钥"],
    environment_key:["good","使用环境变量"],
    stored_account:["good","已保存 Google 登录"],
    account_directory:["neutral","使用外部登录目录"],
    unbound_key:["warn","旧密钥待更新"],
    endpoint_mismatch:["warn","地址不匹配"],
    unreadable:["warn","读取失败"],
    missing:["warn","未配置密钥"]
  };
  const [tone,text]=labels[source] || ["neutral","状态未知"];
  return el("span","badge "+tone,text);
}

function searchCheck(last) {
  if (!last) return "本次启动或更换密钥后还没有实际搜索。";
  const result={
    ok:"搜索成功",
    search_rate_limited:"服务限流，请稍后再试",
    search_unauthorized:"授权失败，请核对密钥和服务权限",
    search_invalid_result:"服务返回了无法读取的内容",
    search_unavailable:"请求失败，请检查网络或服务状态"
  }[last.result] || "请求失败";
  return "最近一次请求 · "+new Date(last.at*1000).toLocaleString("zh-CN")+" · "+result;
}

function providerKey(kind) {
  const search=kind==="web-search";
  const name=search ? "Brave Search 密钥" : "OpenAI 兼容聊天密钥";
  const environment=search ? "BRAVE_SEARCH_API_KEY" : "OPENAI_API_KEY";
  const token=state.token;
  const path="/services/"+kind;
  const panel=el("section","provider-key");
  panel.setAttribute("aria-label",name);
  const head=el("div","key-head");
  const source=el("span");
  const info=el("p");
  const status=el("p","key-notice","正在读取密钥状态…");
  status.setAttribute("role","status");
  const evidence=el("p");
  const actions=el("div","key-row");
  const input=el("input","field-input");
  input.type="password";
  input.autocomplete="new-password";
  input.maxLength=1024;
  input.placeholder="粘贴"+name;
  input.setAttribute("aria-label",name);
  let active,busy=false,editing=false;
  const toggle=button("更换密钥","secondary small",()=>{
    editing=!editing;
    input.value="";
    status.textContent="";
    reflect();
    if (editing) input.focus();
  });
  const save=button("保存密钥","secondary small",()=>sync("save"));
  const clear=button("移除密钥","secondary small",()=>sync("remove"));
  const refresh=button("刷新状态","guide-link",()=>sync("load"));
  head.append(el("strong","",name),source,refresh);
  actions.append(input,save,toggle,clear);
  panel.append(head,info,actions,status,evidence);

  function reflect() {
    const writing=active?.secure && (editing || active.source==="missing");
    actions.hidden=!active;
    input.hidden=save.hidden=!writing;
    toggle.hidden=!active?.secure || active.source==="missing";
    toggle.textContent=editing ? "取消" : active?.saved ? "更换密钥" : "改用本机密钥";
    clear.hidden=!active?.saved || editing;
    input.disabled=toggle.disabled=clear.disabled=busy;
    refresh.disabled=busy || !!input.value;
    save.disabled=busy || !input.value.trim();
    if (!active) return;
    source.replaceChildren(credentialBadge(active.source));
    const details={
      missing:"请核对密钥接收地址。",
      environment_key:"来自 "+environment+"，无需重复填写。",
      stored_key:"密钥保存在服务器，内容已隐藏。"+(active.environment ? "移除后将恢复使用 "+environment+"。" : "")
    };
    info.textContent=active.origin+" · "+details[active.source];
    evidence.textContent=!active.secure ? "请先为服务配置 HTTPS 或本机回环地址。"
      : active.source==="missing" ? "密钥单独保存，开关和其他设置仍需点击「保存配置」。"
      : search ? searchCheck(active.last_check)
      : "仅在使用该服务地址时生效。未自动发起模型请求。";
  }
  async function sync(action) {
    if (busy || token!==state.token) return;
    const remove=action==="remove";
    if (remove && !confirm("移除本机保存的"+name+"？"+(active.environment ? "将继续使用 "+environment+"。" : "后续调用将缺少密钥。"))) return;
    if (action==="save" && !input.value.trim()) return;
    busy=true;
    reflect();
    status.textContent=action==="load" ? "正在读取密钥状态…" : "正在更新密钥…";
    try {
      const options=action==="load" ? {token} : {token,method:"PUT",body:{binding:active.binding,api_key:remove ? "" : input.value.trim()}};
      const {data}=await request(path,options);
      if (token!==state.token) return;
      if (search && state.config?.tool_status) {
        state.config.tool_status.search_key_configured=data.source!=="missing";
        refreshSettingGuide();
      }
      if (!panel.isConnected) return;
      active=data;
      editing=false;
      input.value="";
      status.textContent=remove ? "已移除本机密钥。" : action==="save" ? "密钥已保存，无需重启。" : "";
    } catch(error) {
      if (action==="load" || error.code==="stale_config") {
        active=null;
        input.value="";
        editing=false;
        source.replaceChildren();
        info.textContent=evidence.textContent="";
      }
      status.textContent=({
        invalid_api_key:"请输入不含空格的有效密钥。",
        api_key_save_failed:"无法保存密钥，请检查 chatd 对数据目录的写权限。",
        invalid_service_url:"服务地址不适合保存密钥，请检查服务器配置。",
        stale_config:"服务地址已变更，刷新状态后请重新核对地址。"
      })[error.code] || error.message;
    } finally {
      busy=false;
      reflect();
    }
  }
  input.oninput=()=>{status.textContent="";reflect();};
  input.onkeydown=event=>{if(event.key==="Enter" && !save.disabled)save.click();};
  sync("load");
  return panel;
}
