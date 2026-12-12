"""Reference v1 client. Install aiohttp and supply the platform callbacks."""
import asyncio
import base64
import json
import struct
import uuid
from urllib.parse import urlsplit

from aiohttp import ClientError, ClientSession, ClientTimeout


def event_key(conversation: str, native_event_id: str) -> str:
    """Use the same encoding for an event, its retries, and future references."""
    identity = json.dumps([conversation, native_event_id], ensure_ascii=False, separators=(",", ":"))
    encoded = base64.urlsafe_b64encode(identity.encode("utf-8")).decode("ascii")
    return "v1:" + encoded.rstrip("=")


def chat_message(account, conversation, native_id, actor, parts, *, direct=False,
                 mentioned=False, reply_to=None, sent_at_ms=None, actor_name=None, conversation_title=None,
                 prefer_voice=False):
    event = dict(type="event", account=account, conversation=conversation,
                 external_event_id=event_key(conversation, native_id), actor=actor,
                 kind="message", delivery="conversational",
                 conversation_kind="direct" if direct else "group",
                 hint="interactive" if direct or mentioned else "background",
                 content={"parts": parts})
    if prefer_voice:
        event["prefer_voice"] = True
    if actor_name is not None:
        event["actor_name"] = actor_name
    if conversation_title is not None:
        event["conversation_title"] = conversation_title
    if sent_at_ms is not None:
        event["sent_at_ms"] = sent_at_ms
    if reply_to is not None:
        event["relates_to"] = event_key(conversation, reply_to)
    return event


def interaction(account, conversation, native_id, actor, kind, content, *,
                conversation_kind=None, delivery="immediate", hint="wake"):
    event = dict(type="event", account=account, conversation=conversation,
                 external_event_id=event_key(conversation, native_id), actor=actor,
                 kind=kind, delivery=delivery, hint=hint, content=content)
    if conversation_kind is not None:
        event["conversation_kind"] = conversation_kind
    return event


def immediate_interaction(account, conversation, native_id, actor, action, summary, *, direct=True):
    """One independent UI operation. The action name is local to the adapter."""
    return interaction(account, conversation, native_id, actor, "interaction",
                       {"type": action, "summary": summary},
                       conversation_kind="direct" if direct else "group")


class AccountRoles:
    """One authenticated adapter. Key roles by (bot account, stable platform user ID).
    For same-conversation standard actions only. Supply custom authorization for routes.
    """
    levels = ("guest", "user", "admin")

    def __init__(self, assignments, standard=None):
        self.assignments = dict(assignments)
        self.standard = dict(standard if standard is not None else {"message.send": "guest"})
        if any(role not in self.levels for role in [*self.assignments.values(), *self.standard.values()]):
            raise ValueError("invalid role")
        self.revision = uuid.uuid4().hex

    def stamp(self, event):
        role = self.assignments.get((event["account"], event["actor"]), "guest")
        return dict(event, authz={"role": role, "revision": self.revision})

    async def check(self, check):
        origin, target = check["origin"], check["target"]
        same = all(target.get(key, origin[key]) == origin[key] for key in ("account", "conversation"))
        if "client_id" in target and target["client_id"] != origin.get("client_id"):
            same = False
        roles = (self.assignments.get((origin["account"], actor), "guest") for actor in check["actors"])
        role = min(roles, key=self.levels.index, default="guest")
        operation = check["operation"]
        minimum = self.standard.get(operation)
        # core.role is evaluated by the origin, even when the target is a host tool.
        allowed = operation == "core.role" or (same and minimum is not None
                   and self.levels.index(role) >= self.levels.index(minimum))
        return dict(allowed=allowed, role=role, revision=self.revision)


class PlatformRejected(Exception):
    """The platform explicitly rejected the action and did not publish it."""


class ConfigRejected(Exception):
    """Reject a patch without exposing exception text or configuration values."""

    def __init__(self, code, field=None):
        self.code = code
        self.field = field


class KiraClient:
    def __init__(self, base_url, token, accounts, send_message, *, resolve_image=None, resolve_attachment=None,
                 upload_file=None, send_structured=None, authorization=None, authorize=None, capabilities=(), invoke=None,
                 send_sticker=None, send_voice=None, account_roles=None, adapter_config=None):
        endpoint = urlsplit(base_url)
        if endpoint.scheme not in ("http", "https") or not endpoint.hostname or endpoint.path not in ("", "/"):
            raise ValueError("base_url must be the HTTP(S) gateway origin")
        self.base_url = f"{endpoint.scheme}://{endpoint.netloc}"
        self.headers = {"Authorization": f"Bearer {token}"}
        self.accounts = list(accounts)
        self.send_message = send_message
        self.send_structured = send_structured
        self.media_senders = {"sticker": send_sticker, "voice": send_voice}
        self.resolve_image = resolve_image
        self.resolve_attachment = resolve_attachment
        self.upload_file = upload_file
        self.account_roles = account_roles
        if account_roles is not None:
            if authorization or authorize or capabilities:
                raise ValueError("use account_roles or a custom authorization policy")
            authorization = dict(version=1, revision=account_roles.revision, standard=account_roles.standard)
            authorize = account_roles.check
        self.authorization = authorization
        self.authorize = authorize
        self.capabilities = list(capabilities)
        self.invoke = invoke
        self.adapter_config = adapter_config

    async def run(self, events, on_receipt=None, *, on_turn_status=None):
        """Run one connection. Supply an async iterator of stable-ID event frames."""
        tools = ["message.send"] if self.send_message else []
        if self.upload_file:
            tools.append("file.upload")
        async with ClientSession(headers=self.headers) as http:
            async with http.ws_connect(self.base_url + "/v1/connect") as socket:
                hello = dict(type="hello", version=1, accounts=self.accounts,
                             tools=tools, media={"fetch": self.resolve_image is not None},
                             message_send={"parts": bool(self.send_structured), "reply": bool(self.send_structured)})
                if self.adapter_config is not None:
                    hello["adapter_config"] = dict(version=1, scopes=list(self.adapter_config.scopes))
                if self.account_roles:
                    hello["actor_scope"] = "account"
                if on_turn_status:
                    hello["turn_status"] = True
                if self.media_senders["sticker"]:
                    hello["message_send"]["stickers"] = True
                if self.media_senders["voice"]:
                    hello["message_send"]["voice"] = True
                if self.resolve_attachment is not None:
                    hello["media"]["attachments"] = True
                if self.authorization:
                    hello["authorization"] = self.authorization
                if self.capabilities:
                    hello["capabilities"] = self.capabilities
                await socket.send_json(hello)
                ack = await asyncio.wait_for(socket.receive_json(), 10)
                if ack.get("type") != "hello_ack":
                    raise ConnectionError(f"Handshake failed: {ack.get('code')}")

                async def publish():
                    async for event in events:
                        await socket.send_json(self.account_roles.stamp(event) if self.account_roles else event)

                tasks = {asyncio.create_task(publish())}

                def reap(task):
                    tasks.discard(task)
                    if not task.cancelled() and task.exception():
                        asyncio.create_task(socket.close())

                try:
                    async for frame in socket:
                        if frame.type.name != "TEXT":
                            continue
                        item = json.loads(frame.data)
                        kind = item.get("type")
                        if kind == "receipt" and on_receipt:
                            await on_receipt(item)
                        elif kind == "turn.status" and on_turn_status:
                            await on_turn_status(item)
                        elif kind == "error":
                            raise ConnectionError(f"Gateway error: {item.get('code')}")
                        elif kind == "authz.check":
                            check = item["check"]
                            decision = await self.authorize(check) if self.authorize else {
                                "allowed": False, "role": "guest", "revision": self.authorization["revision"]
                            }
                            await socket.send_json(dict(decision, type="authz.result", request_id=item["request_id"]))
                        elif kind in ("config.get", "config.patch") and self.adapter_config is not None:
                            negotiated = ack.get("adapter_config") or {}
                            if negotiated.get("version") == 1:
                                task = asyncio.create_task(self._config(socket, item, negotiated["scopes"]))
                                tasks.add(task)
                                task.add_done_callback(reap)
                        elif kind in ("action", "media.request"):
                            operation = (self._action(http, socket, item) if kind == "action"
                                         else self._media(socket, item, ack.get("media")))
                            task = asyncio.create_task(operation)
                            tasks.add(task)
                            task.add_done_callback(reap)
                finally:
                    pending = tuple(tasks)
                    for task in pending:
                        task.cancel()
                    await asyncio.gather(*pending, return_exceptions=True)

    async def _config(self, socket, request, scopes):
        account = request.get("account")
        scope = "account" if "account" in request else "instance"
        result = dict(type="config.result", request_id=request["request_id"], ok=False)
        try:
            if scope not in scopes or scope not in self.adapter_config.scopes:
                raise ConfigRejected("unsupported")
            if scope == "account" and (not account or account not in self.accounts):
                raise ConfigRejected("unsupported")
            if request["type"] == "config.get":
                result["snapshot"] = await self.adapter_config.read(account)
            else:
                result["revision"] = await self.adapter_config.patch(account, request["revision"], request["changes"])
            result["ok"] = True
        except ConfigRejected as err:
            result["error"] = {"code": err.code}
            if err.field:
                result["error"]["field"] = err.field
        except Exception:
            # A callback might already have committed. Do not claim it is safe to retry.
            result["error"] = {"code": "unknown"}
        await socket.send_json(result, dumps=lambda obj: json.dumps(obj, ensure_ascii=False, separators=(",", ":")))

    async def _media(self, socket, request, limits):
        attachment = request.get("kind") == "attachment"
        resolver = self.resolve_attachment if attachment else self.resolve_image
        limit_name = "max_attachment_bytes" if attachment else "max_image_bytes"
        if not resolver or not limits or limit_name not in limits or (attachment and not limits.get("attachments")):
            return
        request_id = request["request_id"]
        try:
            if self.authorization and (attachment or "authorization" in request):
                authority = request.get("authorization")
                if authority is None or self.authorize is None:
                    raise PlatformRejected("missing authority")
                target = dict(authority["origin"], account=request["account"], conversation=request["conversation"])
                if target != authority["origin"]:
                    raise PlatformRejected("unexpected media scope")
                decision = await self.authorize(dict(
                    authority, target=target, operation="media.fetch",
                    arguments={key: request[key] for key in ("external_event_id", "part_index", "media_ref")},
                    action_id=None,
                ))
                if not decision["allowed"] or decision["revision"] != authority["revision"]:
                    raise PlatformRejected("authorization changed")
            mime, data = await resolver(request)
        except FileNotFoundError:
            await socket.send_json(dict(type="media.error", request_id=request_id, code="expired"))
            return
        except Exception:
            await socket.send_json(dict(type="media.error", request_id=request_id, code="unavailable"))
            return
        if len(data) > min(limits[limit_name], request["max_bytes"]):
            await socket.send_json(dict(type="media.error", request_id=request_id, code="too_large"))
            return
        await socket.send_json(dict(type="media.begin", request_id=request_id, mime=mime, size_bytes=len(data)))
        prefix = uuid.UUID(request_id).bytes
        chunk = limits["max_chunk_bytes"]
        for number, offset in enumerate(range(0, len(data), chunk)):
            await socket.send_bytes(prefix + struct.pack(">I", number) + data[offset:offset + chunk])
        await socket.send_json(dict(type="media.end", request_id=request_id))

    async def _check_action(self, action):
        args, action_id = action["arguments"], action["action_id"]
        if self.authorization:
            authority = action.get("authorization")
            if authority is None or self.authorize is None:
                raise PlatformRejected("missing authority")
            decision = await self.authorize(dict(
                authority, target={"account": action["account"], "conversation": action["conversation"]},
                operation=action["tool"], arguments=args, action_id=action_id,
            ))
            if not decision["allowed"] or decision["revision"] != authority["revision"]:
                raise PlatformRejected("authorization changed")

    async def _reply_bytes(self, http, kind, item):
        path = item["download_path"]
        ticket = uuid.UUID(path.removeprefix("/v1/files/"))
        allowed = ("audio/mpeg",) if kind == "voice" else ("image/png", "image/jpeg", "image/webp")
        limit = (5 if kind == "voice" else 8) * 1024 * 1024
        if path != f"/v1/files/{ticket}" or item["mime"] not in allowed or not 0 < item["size_bytes"] <= limit:
            raise PlatformRejected("invalid media descriptor")
        async with http.get(self.base_url + path, allow_redirects=False, auto_decompress=False,
                            timeout=ClientTimeout(total=5)) as response:
            if response.status != 200 or response.content_length != item["size_bytes"]:
                raise PlatformRejected("media unavailable")
            return await response.content.readexactly(item["size_bytes"])

    async def _message(self, http, action):
        args, action_id = action["arguments"], action["action_id"]
        target = action["account"], action["conversation"]
        kind = next((k for k in self.media_senders if k in args), None)
        if kind:
            sender = self.media_senders[kind]
            try:
                if not sender:
                    raise PlatformRejected("unsupported media")
                media = await self._reply_bytes(http, kind, args[kind])
            except (PlatformRejected, ClientError, TimeoutError, ValueError, asyncio.IncompleteReadError):
                # Fallback is safe only before any platform send has been attempted.
                if not args.get("text", "").strip():
                    raise PlatformRejected("no text fallback") from None
                await self._check_action(action)
                args = {key: value for key, value in args.items() if key not in self.media_senders}
            else:
                await self._check_action(action)
                descriptor = {key: value for key, value in args[kind].items() if key != "download_path"}
                message_id = await sender(*target, {**args, kind: descriptor}, media, action_id)
                return message_id, {"media_delivered": True}
        if self.send_structured and ("parts" in args or "reply_to" in args):
            message_id = await self.send_structured(*target, args, action_id)
        else:
            message_id = await self.send_message(*target, args["text"], action_id)
        return message_id, {"media_delivered": False} if kind else None

    async def _action(self, http, socket, action):
        args = action["arguments"]
        action_id = action["action_id"]
        message_id = None
        data = None
        try:
            await self._check_action(action)
            if action["tool"] == "message.send":
                message_id, data = await self._message(http, action)
            elif action["tool"] == "file.upload" and self.upload_file:
                path = args["download_path"]
                ticket = uuid.UUID(path.removeprefix("/v1/files/"))
                if path != f"/v1/files/{ticket}":
                    raise PlatformRejected("unexpected file download path")
                async with http.get(self.base_url + path, allow_redirects=False, timeout=ClientTimeout(total=110)) as response:
                    if response.status != 200 or response.content_length != args["size_bytes"]:
                        raise PlatformRejected("download unavailable or content length did not match")
                    await self.upload_file(action["account"], action["conversation"], args["filename"],
                                           response.content, action_id)
            elif self.invoke:
                data = await self.invoke(action)
            else:
                raise PlatformRejected("unsupported tool")
        except PlatformRejected:
            await socket.send_json(dict(type="result", action_id=action_id, ok=False))
        except Exception:
            # An interrupted platform call may already have published the action.
            return
        else:
            result = dict(type="result", action_id=action_id, ok=True)
            if data is not None:
                result["data"] = data
            if isinstance(message_id, str):
                result.setdefault("data", {})["message_id"] = message_id
            await socket.send_json(result)
