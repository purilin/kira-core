// Run with node --test crates/kira-web/tests/*.test.mjs
import test from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";

const read = path => readFileSync(new URL("../src/"+path, import.meta.url), "utf8");
const scripts = ["settings-guide","settings","permissions"].map(name=>read("ui/"+name+".js")).join("\n");

function settings(values={}) {
  const state={schema:new Map(),invalid:new Set(),config:{can_write:true}};
  const api = runInNewContext(scripts + `
    ({groups,settingIndex,settingMatches,settingConflicts,isNonDefault,settingAdvice,localTools,toolFamily})
  `, {
    state,
    $:()=>({addEventListener(){}}),
    getDescription:path=>[path,""],
    draftValue:path=>values[path],
    defaultValue:path=>state.schema.get(path).default,
    valuesEqual:Object.is,
    settingApplies:()=>true,
    readingGuide(){},renderDrawingStatus(){},renderConversationBlacklist(){},
  });
  return {...api,state};
}

test("every editable API field has a single settings location",()=>{
  const source=read("configuration.rs");
  const keys=new Map([...source.matchAll(/const (\w+): &str = "([^"]+)";/g)].map(m=>[m[1],m[2]]));
  const paths=[...source.matchAll(/^\s+path: (?:"([^"]+)"|([A-Z_]+)),/gm)].map(m=>m[1] || keys.get(m[2]));
  const {groups}=settings();
  const indexed=Array.from(groups.flatMap(g=>g.sections.flatMap(([,fields])=>fields)));
  assert.ok(paths.length>50);
  assert.deepEqual(indexed.sort(),paths.sort());
  assert.equal(new Set(indexed).size,indexed.length);
});

test("search uses task aliases and tool names, never draft contents",()=>{
  const secret="not-an-index-key";
  const {state,groups,settingIndex,settingMatches}=settings({
    "persona.system_prompt":secret, "permissions.internal.trusted_role_ceiling":{[secret]:"admin"}
  });
  for (const group of groups) for (const [,paths] of group.sections) {
    for (const path of paths) state.schema.set(path,{});
  }
  const matches=query=>settingIndex().filter(e=>settingMatches(query,e.keywords));
  assert.equal(matches(secret).length,0);
  assert.ok(matches("群聊 唤醒").some(e=>e.path==="attention.wake_keywords"));
  assert.ok(matches("workspace.read").some(e=>e.path==="permissions.internal.min_role"));
  assert.ok(matches("网页搜索密钥").some(e=>e.path==="tools.web_search_enabled"));
  assert.ok(matches("OPENAI_API_KEY".toLowerCase()).some(e=>e.path==="model.provider"));
  assert.ok(matches("语音密钥").some(e=>e.section==="语音回复"));
});

test("non-default view ignores a template entry, includes invalid drafts, and excludes redacted fields",()=>{
  const {state,isNonDefault}=settings({amount:10,custom:true,private:"secret"});
  state.schema.set("amount",{default:10});
  state.schema.set("custom",{default:false});
  state.schema.set("private",{redacted:true});
  assert.equal(isNonDefault("amount"),false);
  assert.equal(isNonDefault("custom"),true);
  assert.equal(isNonDefault("private"),false);
  state.invalid.add("amount");
  assert.equal(isNonDefault("amount"),true);
});

test("only conflicting caps and quiet windows block saving, zero proactive calls only advise",()=>{
  const {settingConflicts,settingAdvice}=settings();
  const total="budget.total_cloud_calls_per_day";
  const proactive="budget.proactive_cloud_calls_per_day";
  const memory="memory.semantic_calls_per_day";
  const wait="attention.max_batch_wait_ms";
  const values={[total]:10,[proactive]:0,[memory]:10,[wait]:500,"attention.direct_quiet_ms":500,"attention.group_quiet_ms":300};
  const v=p=>values[p];
  assert.equal(settingConflicts(v).size,0);
  assert.equal(settingAdvice("主动联系",v)[2],proactive);
  values[proactive]=11;
  values[total]=9;
  values[wait]=400;
  assert.deepEqual([...settingConflicts(v).keys()],[proactive,memory,wait]);
});

test("credential presence is separate from the outcome of the last provider call",()=>{
  const {credentialBadge,searchCheck}=runInNewContext(read("ui/credentials.js")+"\n({credentialBadge,searchCheck})",{
    el:(_tag,_class,text)=>text
  });
  assert.equal(credentialBadge("stored_key"),"已保存密钥");
  assert.equal(credentialBadge("environment_key"),"使用环境变量");
  assert.notEqual(credentialBadge("stored_account"),credentialBadge("stored_key"));
  assert.match(searchCheck(null),/没有实际搜索/);
  assert.match(searchCheck({at:1,result:"search_unauthorized"}),/授权失败/);
  assert.match(searchCheck({at:1,result:"ok"}),/搜索成功/);
});

test("contact guidance follows the selected pace and warns about a disabled budget",()=>{
  const {settingAdvice}=settings();
  for (const [pace,hours] of [["adaptive",2],["frequent",1],["quiet",6]]) {
    const values={"social_contact.pace":pace,"budget.proactive_cloud_calls_per_day":10};
    const [message]=settingAdvice("主动联系",p=>values[p]);
    assert.ok(message.includes("等 "+hours+" 小时"));
  }
  assert.match(settingAdvice("主动联系",()=>0)[0],/不会主动问候/);
});

test("Google login cancels only the pending flow on fold, navigation or sign-out",async()=>{
  const state={token:"admin",view:"settings"};
  const window=new EventTarget(), choices=new EventTarget(), calls=[];
  const element=()=>Object.assign(new EventTarget(),{
    isConnected:true,append(){},replaceChildren(){},setAttribute(){}
  });
  const controls=new Map();
  const login=runInNewContext(read("ui/operations.js")+
    "\n({googleAccountLogin,resetOperations,leave:()=>closeGoogleLogin?.()})",{
    window,state,clearInterval,clearTimeout,el:element,labeledControl:element,
    button(label,style,click){ controls.set(label,click);return element(); },
    async request(path,{method,body}){
      calls.push([method,body.id]);
      return {data:{id:String(calls.length),url:"https://accounts.google.com/",cancelled:true}};
    }
  });
  const start=async()=>{
    choices.open=true;
    login.googleAccountLogin(state.token,choices,()=>{});
    await controls.get("使用 Google 账号登录")();
  };
  await start();
  choices.open=false;
  choices.dispatchEvent(new Event("toggle"));
  await login.leave();
  await start();
  await login.leave();
  await start();
  login.resetOperations();
  window.dispatchEvent(new Event("pagehide"));
  assert.deepEqual(calls.filter(([method])=>method==="DELETE").map(([,id])=>id),["1","3","5"]);
});

test("private continuation links to the shared budget and validates both limits",()=>{
  const {settingAdvice,settingConflicts}=settings();
  const values={"attention.continuation_enabled":true,"budget.proactive_cloud_calls_per_day":0,
    "attention.wait_minutes":61,"attention.max_checks":0};
  const value=p=>values[p];
  const [note,,path]=settingAdvice("私聊延续",value);
  assert.match(note,/暂停/);
  assert.equal(path,"budget.proactive_cloud_calls_per_day");
  assert.equal(settingConflicts(value).size,2);
  values["attention.wait_minutes"]=5;
  values["attention.max_checks"]=3;
  assert.equal(settingConflicts(value).size,0);
});
