// Optional client-side protocol tests, run with node --test (Node 22+).
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInThisContext } from "node:vm";
import { webcrypto } from "node:crypto";
import { File } from "node:buffer";

globalThis.crypto ??= webcrypto;
globalThis.WebSocket ??= { OPEN: 1 };
globalThis.File ??= File;

const source = readFileSync(new URL("../src/ui/web-adapter.js", import.meta.url), "utf8");
const WebAdapter = runInThisContext(source + "\nWebAdapter");
const origin = {client_id:"kira-web",account:"kira",conversation:"group"};

test("interactive UI actions wake individually, ordinary DMs batch and only groups allow background", () => {
  const {client,frames} = setup();
  assert.equal(client.hello().turn_status,true);
  client.publish("direct","me","interaction",{type:"tap",summary:"touch"},{mode:"immediate"});
  client.publish("direct","me","message",{text:"hello"});
  client.publish("group","moon","message",{text:"group"},{mode:"background"});
  assert.deepEqual(frames.map(({conversation_kind,hint,delivery})=>[conversation_kind,hint,delivery]),
    [["direct","wake","immediate"],["direct","interactive","conversational"],["group","background","conversational"]]);
  assert.equal(WebAdapter.route("direct","background").hint,"interactive");
  assert.deepEqual(WebAdapter.route("group","wake"),{conversation_kind:"group",hint:"wake",delivery:"conversational"});
});

function setup() {
  const frames = [];
  const messages = [];
  const client = new WebAdapter({
    trace() {},
    deliver(room,message) { messages.push({room,...message}); }
  });
  client.ws = {readyState: WebSocket.OPEN, send(data) {
    frames.push(typeof data === "string" ? JSON.parse(data) : data);
  }};
  client.ready = true;
  return {client, frames, messages};
}

test("batch role uses all senders, denies unknown and cross-room operations, invalidates old grants", () => {
  const {client,frames} = setup();
  const revision = client.revision;
  const grant = {origin,actors:["star","moon"],revision};
  assert.equal(client.check(grant,"room.info","group").allowed,true);
  assert.equal(client.check(grant,"message.react","group").allowed,false);
  assert.equal(client.check(grant,"message.send","direct").allowed,false);
  assert.equal(client.check(grant,"unknown","group").allowed,false);
  assert.equal(client.check({...grant,actors:["nobody"]},"message.send","group").allowed,false);
  client.setRole("star","admin");
  assert.equal(frames.at(-1).type,"authz.changed");
  assert.equal(client.check(grant,"room.info","group").allowed,false);
  const current = client.check({...grant,revision:client.revision},"message.react","group");
  assert.equal(current.allowed,true);
  assert.equal(current.role,"user");
});

test("structured sends render in order, acknowledge each action and reject stale revisions", async () => {
  const {client,frames,messages} = setup();
  const action = {
    tool:"message.send", account:"kira", conversation:"group",
    authorization:{origin,actors:["moon"],revision:client.revision},
    arguments:{parts:[{type:"mention",actor:"moon"},{type:"text",text:"你好"}],reply_to:"e1"}
  };
  for (const action_id of [1,2]) await client.action({...action,action_id},client.ws);
  assert.equal(messages[0].text,"@月白 你好");
  assert.equal(messages[0].reply,"e1");
  assert.deepEqual(frames.map(f=>f.data.message_id),["out-1","out-2"]);
  client.setRole("moon","guest");
  await client.action({...action,action_id:3},client.ws);
  assert.equal(frames.at(-1).ok,false);
  assert.equal(messages.length,2);
});

test("media stays local until requested and requires matching scope, event and part", async () => {
  const {client,frames} = setup();
  const file = new File(["abcdefgh"],"sample.txt",{type:"text/plain"});
  const media_ref = "opaque";
  const e = client.publish("group","moon","message",{parts:[{type:"file",media_ref}]},{mode:"immediate",file});
  assert.equal(e.hint,"wake");
  assert.equal(frames.length,1);
  const query = {kind:"attachment",request_id:crypto.randomUUID(), account:"kira", conversation:"group",
    external_event_id:e.external_event_id, part_index:0, media_ref, max_bytes:16,
    authorization:{origin,actors:["moon"],revision:client.revision}};
  client.limits = {max_chunk_bytes:5};
  for (const bad of [{conversation:"direct"},{external_event_id:"wrong"},{part_index:1},{authorization:null},{max_bytes:2}]) {
    await client.upload({...query,...bad},client.ws);
    assert.equal(frames.at(-1).type,"media.error");
  }
  await client.upload(query,client.ws);
  const [begin,first,second,end] = frames.slice(-4);
  assert.equal(begin.size_bytes,8);
  assert.equal(new DataView(second.buffer).getUint32(16),1);
  assert.equal(Buffer.concat([first.slice(20),second.slice(20)]).toString(),"abcdefgh");
  assert.equal(end.type,"media.end");
});

test("media is negotiated separately and a failed download preserves the text once", async () => {
  const {client,frames,messages} = setup();
  assert.equal(client.hello().message_send.voice,true);
  assert.equal(client.hello().message_send.stickers,true);
  const event = client.publish("group","moon","message",{text:"hi"},{preferVoice:true});
  assert.equal(event.prefer_voice,true);
  const action = {account:"kira",conversation:"group",tool:"message.send",
    authorization:{origin,actors:["moon"],revision:client.revision}};
  const voice={mime:"audio/mpeg",size_bytes:128,download_path:"https://outside.invalid/file"};
  await client.action({...action,action_id:1,arguments:{voice,text:"hi"}},client.ws);
  assert.equal(messages.length,1);
  assert.equal(messages[0].text,"hi");
  assert.equal(frames.at(-1).data.media_delivered,false);
  await client.action({...action,action_id:2,arguments:{sticker:{...voice,id:1},text:""}},client.ws);
  assert.equal(frames.at(-1).ok,false);
  assert.equal(messages.length,1);
  client.download=async()=>new File(["test"],"test.mp3",{type:"audio/mpeg"});
  await client.action({...action,action_id:3,arguments:{voice,text:"again"}},client.ws);
  assert.equal(messages.at(-1).file.type,"audio/mpeg");
  assert.equal(frames.at(-1).data.media_delivered,true);
});
