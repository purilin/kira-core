"use strict";

// The browser is a platform client. All messages, permission checks and tool
// receipts use the adapter protocol. Only bootstrap and file transport use HTTP.
class WebAdapter {
  static people = {
    me: { name: "我", role: "user" },
    moon: { name: "月白", role: "user" },
    star: { name: "星野", role: "guest" },
  };
  static rooms = { direct: "私聊", group: "星光小组" };
  static roles = ["guest", "user", "admin"];
  static operations = {
    "message.send": "guest", "media.fetch": "user", "file.upload": "user",
    "core.role": "guest", "room.info": "guest", "message.react": "user",
  };

  static randomId() {
    const c = globalThis.crypto;
    if (typeof c?.randomUUID === "function") return c.randomUUID();
    const bytes = new Uint8Array(16);
    if (typeof c?.getRandomValues === "function") c.getRandomValues(bytes);
    else for (let i = 0; i < 16; i++) bytes[i] = Math.floor(Math.random() * 256);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const hex = Array.from(bytes, b => b.toString(16).padStart(2, "0")).join("");
    return `${hex.slice(0,8)}-${hex.slice(8,12)}-${hex.slice(12,16)}-${hex.slice(16,20)}-${hex.slice(20)}`;
  }

  constructor(ui) {
    this.ui = ui;
    this.people = structuredClone(WebAdapter.people);
    this.revision = WebAdapter.randomId();
    this.files = new Map();
    this.ready = false;
  }

  hello() {
    const object = properties => ({type:"object", properties, required:Object.keys(properties), additionalProperties:false});
    return {
      type:"hello", version:1, accounts:["kira"], actor_scope:"account",
      tools:["message.send","file.upload"], processing:true, turn_status:true,
      message_send:{parts:true, reply:true, stickers:true, voice:true}, media:{fetch:true, attachments:true},
      authorization:{version:1, revision:this.revision,
        conversation_results:["room.info","message.react"],
        standard:{"message.send":"guest","media.fetch":"user","file.upload":"user"}},
      conversation_guidance:{
        common:"网页聊天支持引用、轻触和表情回应。可用平台文档查询本会话资料 room.info 和表情回应 message.react。",
        group:"星光小组中的不同昵称代表不同参与者。"
      },
      capabilities:[
        {id:"room.info",category:"room",description:"查看本会话的名称和参与者",effect:"read",min_role:"guest",
          input_schema:object({}),output_schema:object({title:{type:"string"},members:{type:"array",items:object({actor:{type:"string"},name:{type:"string"}})}})},
        {id:"message.react",category:"message",description:"给当前会话的一条消息添加表情回应",usage:"当前消息使用 trigger_event_id，其他消息使用 external_event_id",effect:"write",activity_kind:"reacted",min_role:"user",
          input_schema:object({message_id:{type:"string"},emoji:{type:"string",enum:["❤️","👍","✨","😆"]}}),output_schema:object({applied:{type:"boolean"}})}
      ]
    };
  }

  async connect() {
    this.close();
    const attempt = this.attempt = WebAdapter.randomId();
    this.ui.connection("connecting");
    try {
      const {data} = await request("/chat/ticket", {method:"POST"});
      if (attempt !== this.attempt) return;
      const url = new URL("/admin/chat/socket", location.href);
      url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
      const ws = this.ws = new WebSocket(url, ["kira.chat.v1", "ticket-" + data.ticket]);
      ws.onopen = () => this.ws === ws && this.send(this.hello());
      ws.onmessage = ({data}) => {
        if (ws !== this.ws) return;
        let frame;
        try {
          frame = JSON.parse(data);
        } catch {
          return;
        }
        this.ui.trace("in", frame);
        this.receive(frame,ws);
      };
      ws.onclose = () => {
        if (ws !== this.ws) return;
        this.ws = null;
        this.ready = false;
        this.ui.connection("closed");
      };
    } catch (err) {
      if (this.attempt === attempt) this.ui.connection("closed", err.message);
    }
  }

  close() {
    this.attempt = null;
    this.ws?.close();
    this.ws = null;
    this.ready = false;
  }

  send(frame) {
    if (this.ws?.readyState !== WebSocket.OPEN) return false;
    this.ws.send(JSON.stringify(frame));
    this.ui.trace("out", frame);
    return true;
  }

  setRole(actor, role) {
    this.people[actor].role = role;
    this.revision = WebAdapter.randomId();
    if (this.ready) this.send({type:"authz.changed",account:"kira",revision:this.revision});
  }

  check(auth, operation, room) {
    const denied = {allowed:false,role:"guest",revision:this.revision};
    const origin = auth?.origin;
    if (!origin || origin.client_id !== "kira-web" || origin.account !== "kira" ||
        !Object.hasOwn(WebAdapter.rooms,room) || room !== origin.conversation ||
        (auth.revision && auth.revision !== this.revision)) return denied;
    const roles = WebAdapter.roles;
    const ranks = auth.actors.map(id => this.members(room).includes(id) ? roles.indexOf(this.people[id].role) : -1);
    const rank = ranks.length ? Math.min(...ranks) : 0;
    const minimum = roles.indexOf(WebAdapter.operations[operation]);
    return {allowed:minimum >= 0 && rank >= minimum,role:roles[rank] || "guest",revision:this.revision};
  }

  receive(frame,ws) {
    switch(frame.type) {
      case "hello_ack":
        this.ready = true;
        this.limits = frame.media;
        this.ui.connection("ready");
        break;
      case "authz.check": {
        const q = frame.check;
        const answer = this.check(q, q.operation, q.origin?.conversation);
        if (q.target?.client_id !== "kira-web" || q.target.account !== "kira" || q.target.conversation !== q.origin?.conversation) answer.allowed = false;
        this.send({type:"authz.result",request_id:frame.request_id,...answer});
        break;
      }
      case "action": this.action(frame, ws); break;
      case "media.request": this.upload(frame, ws); break;
      default: this.ui.event(frame);
    }
  }

  async download(item, kind) {
    if (!/^\/v1\/files\/[0-9a-f-]{36}$/.test(item.download_path) ||
        !Number.isSafeInteger(item.size_bytes) || item.size_bytes <= 0 || item.size_bytes > 32*1024*1024)
      throw new Error("bad_ticket");
    const response = await fetch("/admin/v1/chat/files/"+item.download_path.split("/").pop(),
      {headers:{Authorization:"Bearer "+state.token},cache:"no-store",redirect:"error"});
    if (!response.ok) throw new Error("download_failed");
    const blob = await response.blob();
    if (blob.size !== item.size_bytes) throw new Error("download_changed");
    const images = {png:"image/png",jpg:"image/jpeg",jpeg:"image/jpeg",webp:"image/webp"};
    if (kind === "voice" && item.mime === "audio/mpeg") return new File([blob],"语音.mp3",{type:item.mime});
    if (kind === "sticker") {
      const ext = Object.keys(images).find(key=>images[key] === item.mime);
      if (ext) return new File([blob],"表情-"+item.id+"."+ext,{type:item.mime});
    }
    if (kind !== "file") throw new Error("unsupported_media");
    const dot = item.filename.lastIndexOf(".");
    const mime = dot > 0 ? images[item.filename.slice(dot + 1).toLowerCase()] : undefined;
    return new File([blob],item.filename,{type:mime || "application/octet-stream"});
  }

  async action(frame, ws) {
    const {authorization, tool, arguments:args, action_id, conversation:room} = frame;
    const done = result => ws === this.ws && this.send({type:"result",action_id,...result});
    const permitted = () => frame.account === "kira" && authorization?.revision === this.revision &&
      this.check(authorization,tool,room).allowed;
    if (!permitted()) return done({ok:false,error:{code:"permission_denied"}});
    try {
      let data;
      switch(tool) {
        case "room.info":
          data = {title:WebAdapter.rooms[room],members:this.members(room).map(actor=>({actor,name:this.people[actor].name}))};
          break;
        case "message.react":
          if (!this.ui.react(room,args.message_id,args.emoji)) throw new Error("unknown_message");
          data = {applied:true};
          break;
        case "message.send":
        case "file.upload": {
          let file;
          const kind = tool === "file.upload" ? "file" : args.voice ? "voice" : args.sticker ? "sticker" : null;
          if (kind) {
            try { file = await this.download(kind === "file" ? args : args[kind], kind); }
            catch (error) { if (kind === "file" || !args.text?.trim()) throw error; }
            if (!permitted() || ws !== this.ws) throw new Error("permission_denied");
          }
          const id = "out-"+action_id;
          const text = args.parts?.map(part => part.type === "mention"
            ? "@" + (this.people[part.actor]?.name || part.name || part.actor) + " "
            : part.text).join("") || args.text || "";
          this.ui.deliver(room,{id, actor:"assistant", time:Date.now(), text, reply:args.reply_to, file});
          data = {message_id:id};
          if (kind && kind !== "file") data.media_delivered = !!file;
          break;
        }
        default: throw new Error("unsupported");
      }
      done({ok:true,data});
    } catch (error) {
      done({ok:false,error:{code:error.message}});
    }
  }

  members(room) { return room === "direct" ? ["me"] : Object.keys(this.people); }

  static route(room, mode = "interactive") {
    const immediate = mode === "immediate";
    const hint = immediate || mode === "wake" ? "wake" :
      mode === "background" && room === "group" ? "background" : "interactive";
    return {conversation_kind:room, hint, delivery:immediate ? "immediate" : "conversational"};
  }

  publish(room,actor,kind,content,{mode,related,file,preferVoice=false}={}) {
    if (!this.ready) return;
    const person = this.people[actor];
    const event = {type:"event",account:"kira",conversation:room,...WebAdapter.route(room,mode),conversation_title:WebAdapter.rooms[room],
      actor,actor_name:person.name,authz:{revision:this.revision,role:person.role},kind,content,
      sent_at_ms:Date.now(),external_event_id:WebAdapter.randomId(),relates_to:related};
    if (preferVoice) event.prefer_voice = true;
    if (!this.send(event)) return;
    if (file) {
      const index = content.parts.length-1;
      this.files.set(content.parts[index].media_ref, {file,index,id:event.external_event_id,room,actor});
    }
    return event;
  }

  async upload(frame,ws) {
    const {request_id,media_ref,external_event_id,conversation,authorization}=frame;
    const fail = code => this.ws === ws && this.send({type:"media.error",request_id,code});
    const item = this.files.get(media_ref);
    if (!item || item.id !== external_event_id || item.room !== conversation ||
        frame.account !== "kira" || item.index !== frame.part_index) return fail("expired");
    const file = item.file;
    const allowed = () => authorization ? authorization.revision === this.revision && this.check(authorization,"media.fetch",conversation).allowed :
      frame.kind !== "attachment" && file.type === frame.mime && this.people[item.actor].role !== "guest";
    if (!allowed()) return fail("unavailable");
    if (file.size>frame.max_bytes) return fail("too_large");
    const step = this.limits?.max_chunk_bytes;
    if (!step) return fail("unavailable");
    this.send({type:"media.begin",request_id,mime:file.type || "application/octet-stream",size_bytes:file.size});
    const uuid = request_id.replaceAll("-","").match(/../g).map(s=>parseInt(s,16));
    try {
      for (let offset=0;offset<file.size;offset+=step) {
        const data = new Uint8Array(await file.slice(offset,offset+step).arrayBuffer());
        while (ws.bufferedAmount>1024*1024 && ws.readyState===WebSocket.OPEN) await new Promise(ok=>setTimeout(ok,16));
        if (this.ws!==ws || ws.readyState!==WebSocket.OPEN) return;
        if (!allowed() || !this.files.has(media_ref)) return fail("unavailable");
        const packet = new Uint8Array(20+data.length);
        packet.set(uuid);
        new DataView(packet.buffer).setUint32(16,offset/step);
        packet.set(data,20);
        ws.send(packet);
      }
      this.send({type:"media.end",request_id});
    } catch {fail("unavailable");}
  }
}
