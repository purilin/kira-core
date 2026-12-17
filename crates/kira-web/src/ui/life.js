"use strict";

const lifePanel = (() => {
  const root = $("life-view");
  const modes = {free:"闲暇", focus:"专注", meal:"用餐", sleep:"睡眠"};
  let date = "today", version = 0, dirty = false, busy = false;
  const canLeave = () => !busy && (!dirty || confirm("放弃还没保存的作息修改？"));
  function reset() {
    version++;
    dirty = busy = false;
    date = "today";
    root.replaceChildren();
  }
  function field(type, value, title) {
    const input = el("input");
    input.type = type;
    if (type === "checkbox") input.checked = value;
    else input.value = value;
    input.setAttribute("aria-label", title);
    return input;
  }
  function select(values, value, title) {
    const input = el("select");
    input.setAttribute("aria-label",title);
    Object.entries(values).forEach(([key,label]) => input.add(new Option(label,key)));
    input.value = value;
    return input;
  }
  async function save(method, body) {
    if (busy || (method === "PATCH" && !canLeave())) return;
    const turn = version;
    busy = root.inert = true;
    try {
      await request("/life", {method,body});
      if (turn !== version) return;
      dirty = false;
      setNotice("已更新日程");
      await load(date,true);
    } catch (e) {
      if (turn === version) setNotice("未保存，请检查权限和日程版本。" + e.message,"danger");
    } finally {
      root.inert = busy = false;
    }
  }
  function editor(data) {
    const panel = el("details","life-card");
    panel.append(el("summary","","编辑每日作息"));
    const form = el("form"), options = el("div","life-controls"), rows = el("div");
    const enabled = field("checkbox",data.routine.enabled,"启用作息");
    const autonomous = field("checkbox",data.routine.autonomous,"空闲时自主规划");
    const jitter = field("number",data.routine.jitter,"浮动分钟");
    jitter.min = "0"; jitter.max = "30"; jitter.required = true;
    for (const [input,text] of [[enabled,"启用作息"],[autonomous,"空闲时自主规划"],[jitter,"分钟浮动"]]) {
      const label = el("label");
      label.append(input,text);
      options.append(label);
    }
    function add(slot) {
      const row = el("div","life-edit");
      const time = field("time",slot.start,"起始时间");
      const mode = select(modes,slot.mode,"状态");
      const activities = field("text",slot.activities.join(" | "),"活动候选");
      activities.required = time.required = true;
      row.append(time,mode,activities,button("移除","secondary small",()=>{row.remove(); dirty = true;}));
      rows.append(row);
    }
    data.routine.slots.forEach(add);
    const actions = el("div","life-controls");
    const submit = el("button","button primary","保存作息");
    submit.type = "submit";
    actions.append(button("添加时段","secondary",()=>{add({start:"",mode:"free",activities:[]});dirty=true;}),
      button("恢复预设","secondary",()=>{
        rows.replaceChildren();
        data.defaults.slots.forEach(add);
        enabled.checked = data.defaults.enabled;
        autonomous.checked = data.defaults.autonomous;
        jitter.value = data.defaults.jitter;
        dirty = true;
      }), submit);
    form.oninput = () => {dirty = true;};
    form.onsubmit = e => {
      e.preventDefault();
      const slots = [...rows.children].map(row=>{
        const [time,mode,activities] = row.children;
        return {start:time.value,mode:mode.value,activities:activities.value.split("|").map(v=>v.trim())};
      }).sort((a,b)=>a.start.localeCompare(b.start));
      if (slots[0]?.start !== "00:00" || slots.length > 24 || slots.some((s,i) =>
        s.start === slots[i-1]?.start || s.activities.length > 8 || s.activities.some(v=>!v || [...v].length>48))) {
        setNotice("请从 00:00 开始，最多 24 个时段，时间不能重复。每段填 1–8 个候选，每项最多 48 字。","danger");
        return;
      }
      save("PUT",{revision:data.revision,routine:{enabled:enabled.checked,autonomous:autonomous.checked,jitter:Number(jitter.value),slots}});
    };
    form.append(options,el("p","","自主规划每日最多用一次普通模型额度，只挑选后续活动。开启跨会话记忆后，会参考近期兴趣和约定所在的时段。用 | 分隔候选，按起始时间自动排序。修改模板会更新今天和明天的安排。"),rows,actions);
    panel.append(form);
    return panel;
  }
  function render(data) {
    const card = el("div","life-card");
    const controls = el("div","life-controls");
    const day = data.day;
    const picker = field("date",data.selected,"选择日期");
    picker.onchange = () => { if (picker.value) load(picker.value); };
    controls.append(picker);
    for (const [key,name] of [["yesterday","昨天"],["today","今天"],["tomorrow","明天"]]) {
      controls.append(button(name,"secondary small",()=>load(key)));
    }
    const label = {local:"本地安排",model:"自主规划",fallback:"保留本地安排"};
    card.append(controls,el("p","",data.zone + " · 现在 " + data.clock + " · " +
      (data.routine.enabled ? label[day?.planner] || "暂无日程" : "作息已停用")));
    if (data.recent_activity) {
      const {time,activity} = data.recent_activity;
      card.append(el("p","",time+" · "+activity+"。仅影响当前时段的近况，最多保留 15 分钟。"));
    }
    day?.plan.forEach((entry,i)=>{
      const active = i === data.current_slot;
      const row = el("div","life-item" + (active ? " live" : ""));
      row.append(el("time","",entry.start),el("span","", active ? "当前" : modes[entry.mode]));
      if (state.config?.can_write && data.routine.enabled && (data.selected>data.today || (data.current_slot!=null && i>=data.current_slot)) && entry.activities.length>1) {
        const choice = select(entry.activities,entry.choice,entry.start+" 活动");
        const change = n=>save("PATCH",{day:day.day,revision:day.revision,slot:i,choice:n});
        choice.onchange = () => {const value = Number(choice.value); choice.value=entry.choice; change(value);};
        row.append(choice);
        if (entry.edited) row.append(button("还原","secondary small",()=>change(-1)));
      } else row.append(el("strong","",entry.activities[entry.choice]));
      card.append(row);
    });
    card.append(el("p","","时段切换自动生效。睡眠暂停自发问候和群巡检，专注时减少群巡检。明确唤醒、即时互动和已约定的提醒照常处理。"));
    const timeline = el("div","life-card");
    const log = data.timeline;
    const names = {sent:"发送消息",viewed:"阅读群聊",published:"发布动态",commented:"发表评论",reacted:"互动",web_fetch:"阅读网页",web_search:"搜索网页",image_generate:"生成图片"};
    const reasons = {own_activity:"回想自身经历",linked_resume:"接续关联私聊",linked_topic:"联想到相同话题",thought:"带入挂念"};
    timeline.append(el("h3","","当天经历"),el("p","", "当前还有 " + log.thoughts + " 条挂念、" + log.follow_ups + " 个约定。这里仅显示已阅读的群聊和成功动作，附上当轮回忆的原因。"));
    if (!log.items.length) timeline.append(el("p","","这天还没有记录。"));
    for (const item of log.items) {
      const row = el("div","life-item experience");
      row.append(el("time","",item.clock),el("strong","",names[item.kind] || item.kind),el("span","",item.platform),el("span","",reasons[item.recall] || ""));
      timeline.append(row);
    }
    if (log.more) timeline.append(el("p","","仅列出这天最近的 50 项。"));
    root.replaceChildren(...(data.today===data.selected?[behaviorPanel(data.zone)]:[]),...(state.config?.can_write?[editor(data)]:[]),card,timeline);
  }
  async function load(next = date, saved = false) {
    if (!saved && !canLeave()) return;
    const turn = ++version;
    try {
      const {data} = await request("/life?day="+encodeURIComponent(next));
      if (turn !== version) return;
      date = next;
      dirty = false;
      render(data);
    } catch(e) {if (turn === version) setNotice(e.message,"danger");}
  }
  return {load,reset,canLeave,get dirty(){return dirty;}};
})();
