"use strict";

// Only the selected pane is mounted. Never use a remote title as HTML.
function behaviorPanel(zone) {
  const root=el("section","life-card behavior"), nav=el("div","life-controls behavior-nav"),
    body=el("div","behavior-body"), notes=el("p");
  const kinds={revisit:"稍后回看",task:"文字整理",create:"创作文稿",research:"网页研究",watch:"网页变化",feed:"RSS / Atom"};
  const states={waiting:"等待",running:"进行中",done:"已完成",paused:"已暂停",cancelled:"已取消",failed:"未完成"};
  const why={created:"已加入",started:"获得空闲时间",recovered:"中断后恢复",completed:"已完成",pause:"手动暂停",resume:"恢复执行",cancel:"手动取消",
    authorization:"需要重新授权或平台上线",budget:"为交谈保留额度，稍后再试",declined:"模型选择暂不处理",timeout:"等待超时",busy:"优先处理对话",
    collected:"资料已保存",baseline:"首次快照",unchanged:"没有变化",changed:"发现更新",web_disabled:"需要开启网页访问和自主浏览",
    fetch_failed:"无法读取来源",search_failed:"搜索暂时失败，最多尝试三次",search_limit:"今日搜索额度已用完，稍后再检查",search_unauthorized:"请检查搜索服务密钥",model_unavailable:"模型尚未配置",model_failed:"模型请求失败",search_disabled:"需要配置搜索"};
  const clock=ms=>{const opts={month:"numeric",day:"numeric",hour:"2-digit",minute:"2-digit",hour12:false};try{return new Date(ms).toLocaleString("zh-CN",{...opts,timeZone:zone && zone!=="system"?zone:undefined});}catch{return new Date(ms).toLocaleString("zh-CN",opts);}};
  const write=state.config?.can_write;
  const tiny=(name,fn)=>button(name,"secondary small",fn);
  let tab="待办",data,token=0;
  const refresh=tiny("刷新",load);
  const head=el("div","panel-heading");
  head.append(el("h2","","此刻与计划"),refresh);
  root.append(head,notes,nav,body);
  function row(title,info){
    const node=el("div","behavior-row"), desc=el("div");
    desc.append(el("strong","",title),el("small","",info));
    node.append(desc);
    body.append(node);
    return node;
  }
  async function load(){
    const v=++token;
    try{
      const response=await request("/behavior");
      if(v!==token)return;
      data=response.data;
      render();
    }catch(e){notes.textContent="无法读取任务。"+e.message;}
  }
  async function change(value,method="POST"){
    root.inert=true;
    try{await request("/behavior",{method,body:value}); await load();}
    catch(e){setNotice("未能保存，请检查输入或刷新后重试。","danger");}
    finally{root.inert=false;}
  }
  function create(){
    const form=el("form","behavior-form"), name=el("input"), type=el("select"), url=el("input"), delay=el("input"), interval=el("input");
    for(const [key,value] of Object.entries(kinds))type.add(new Option(value,key));
    function field(title,control){
      const label=el("label","",title);label.append(control);form.append(label);return label;
    }
    name.required=true;name.maxLength=160;name.placeholder="例如，整理一份周末读书计划";
    delay.type=interval.type="number";delay.min=0;delay.max=525600;delay.value=0;
    interval.min=30;interval.max=43200;interval.value=360;
    url.type="url";url.placeholder="https://";url.maxLength=1024;url.pattern="https://.+";
    field("方式",type);field("主题",name);field("延后分钟",delay);
    const source=field("公共网址",url),repeat=field("检查间隔（分钟）",interval);
    const researchNote=el("p","prompt-note",data.search
      ? "网址可选。留空时，主题会发送给网页搜索服务，计入每日搜索额度。"
      : "当前无法搜索。请指定网址，或先在网页访问设置里开启搜索并保存密钥。");
    form.append(researchNote);
    type.onchange=()=>{
      researchNote.hidden=type.value!=="research";
      repeat.hidden=interval.disabled=!["watch","feed"].includes(type.value);
      source.hidden=url.disabled=repeat.hidden && type.value!=="research";
      url.required=!url.disabled && (type.value!=="research" || !data.search);
    };type.onchange();
    const save=el("button","button primary small","添加计划");
    form.append(save);
    form.onsubmit=e=>{
      e.preventDefault();
      const item={op:"add",kind:type.value,title:name.value.trim(),delay_minutes:Number(delay.value)};
      if(!url.disabled && url.value.trim())item.url=url.value.trim();
      if(!interval.disabled)item.interval_minutes=Number(interval.value);
      change(item);
    };
    body.append(form);
  }
  function render(){
    const pending=data.tasks.filter(t=>t.state!=="done");
    const status=data.enabled?"空闲时处理":"后台执行已关闭，计划仍会保存";
    notes.textContent=status+" · "+pending.length+" 项待办 · "+data.social.length+" 项挂念与约定";
    nav.replaceChildren();body.replaceChildren();
    for(const name of ["待办","已完成","社交","兴趣","足迹"]){
      const b=tiny(name,()=>{tab=name;render();});
      b.setAttribute("aria-pressed",String(tab===name));nav.append(b);
    }
    if(tab==="待办"){
      if(write)create();
      const tip=(text,label,group,section,path)=>{
        const line=el("p","",text+" ");
        line.append(tiny(label,()=>openSettings(group,section,path)));body.append(line);
      };
      if(!data.enabled)tip("开启后会在空闲时间继续处理。","后台任务设置","tools","后台任务","tools.background_tasks");
      if(data.allowance<2||data.total_limit<2)tip("文字整理、创作和研究的总额度与主动额度都需至少 2 次。","每日额度","memory","每日额度","budget.proactive_cloud_calls_per_day");
      if(!data.network)tip("订阅和指定网址研究需要开启网页访问与自主浏览。","网页访问设置","tools","网页访问","tools.web_fetch_enabled");
    }
    if(tab==="待办"||tab==="已完成"){
      for(const t of data.tasks.filter(t=>(t.state==="done")===(tab==="已完成"))){
        const node=row(t.title,kinds[t.kind]+" · "+states[t.state]+" · "+(why[t.reason]||"等待")+" · "+clock(t.state==="waiting"?t.due:t.updated));
        if(t.result){
          const result=el("p","behavior-text",t.result);node.firstChild.append(result);
          node.append(tiny("查看结果",async()=>{
            try{const {data}=await request("/behavior?id="+t.id);
              result.textContent=data.tasks[0]?.result||"结果已过期";
            }catch(e){setNotice(e.message,"danger");}
          }));
        }
        if(write&&t.state!=="done"){
          const paused=["paused","failed"].includes(t.state);
          node.append(tiny(paused?"恢复":"暂停",()=>change({id:t.id,op:paused?"resume":"pause"})),
            tiny("取消",()=>{if(confirm("取消这项计划并清除结果？"))change({op:"cancel",id:t.id});}));
        }
      }
    }
    if(tab==="社交"){
      for(const x of data.social)row(x.title,x.kind==="contact"?"挂念 · "+clock(x.expires)+" 前":"约定 · "+clock(x.due));
      for(const [platform,account,room,until] of data.focus)row("关注 "+room,platform+" / "+account+" · 至 "+clock(until));
    }
    if(tab==="兴趣"){
      body.append(el("p","","偏好会影响自主规划。按近期完成的任务和订阅更新计分，同一话题每天只计一次，14 天衰减一半。"));
      for(const item of data.interests){
        const node=row(item.name,"近 60 天有 "+item.days+" 天相关活动");
        const meter=el("meter");meter.max=100;meter.value=item.score;meter.title=item.score+" / 100";node.append(meter);
        const sel=el("select");sel.setAttribute("aria-label",item.name+" 偏好");
        for(const [value,label] of [[0,"自然变化"],[1,"偏爱"],[-1,"减少"]])sel.add(new Option(label,value));
        sel.value=item.affinity;sel.disabled=!write;
        sel.onchange=()=>change({label:item.id,affinity:Number(sel.value)},"PATCH");
        node.append(sel);
      }
    }
    if(tab==="足迹"){
      for(const x of data.log)row(why[x.reason]||"状态更新",clock(x.at)+" · "+states[x.state]+" · 计划 "+x.id);
    }
    if(!body.querySelector(".behavior-row"))body.append(el("p","","这里暂时没有记录。"));
  }
  load();
  return root;
}
