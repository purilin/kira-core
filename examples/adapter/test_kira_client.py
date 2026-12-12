import struct
import unittest
import uuid
from kira_client import AccountRoles, KiraClient, PlatformRejected, event_key, chat_message, interaction, immediate_interaction


class AdapterMapping(unittest.TestCase):
    def test_interactive_platform_operation(self):
        item = immediate_interaction("app", "view", "1", "me", "tap", "touch")
        self.assertEqual((item["kind"], item["conversation_kind"], item["delivery"], item["hint"]),
                         ("interaction", "direct", "immediate", "wake"))
        self.assertEqual(item["content"], {"type": "tap", "summary": "touch"})

    def test_same_native_id_in_two_rooms_has_different_keys(self):
        first = chat_message("bot", "群甲", "42", "me", [], mentioned=True)
        second = chat_message("bot", "群乙", "42", "me", [])
        self.assertNotEqual(first["external_event_id"], second["external_event_id"])
        self.assertEqual(first["external_event_id"], event_key("群甲", "42"))
        reply = chat_message("bot", "群甲", "43", "me", [], reply_to="42")
        self.assertEqual(reply["relates_to"], first["external_event_id"])
        self.assertEqual(first["hint"], "interactive")
        self.assertEqual(second["hint"], "background")
        self.assertEqual(interaction("bot", "群甲", "wake", "me", "button", {})["delivery"], "immediate")


class AdapterCallbacks(unittest.IsolatedAsyncioTestCase):
    async def test_roles_follow_only_the_same_adapter_account_and_actor(self):
        roles = AccountRoles({("bot", "42"): "admin"})
        for room in ("dm", "group"):
            event = chat_message("bot", room, "1", "42", [], direct=room == "dm")
            self.assertEqual(roles.stamp(event)["authz"]["role"], "admin")
            self.assertEqual(roles.stamp(dict(event, account="other"))["authz"]["role"], "guest")
            self.assertEqual(AccountRoles({}).stamp(event)["authz"]["role"], "guest")
        check = dict(origin={"account":"bot","conversation":"dm"},target={"account":"bot","conversation":"group"},
                     actors=["42"],operation="message.send")
        self.assertFalse((await roles.check(check))["allowed"])
        check["operation"] = "core.role"
        self.assertEqual((await roles.check(check))["role"],"admin")
        self.assertEqual((await roles.check(dict(check,actors=["42","99"])))["role"],"guest")

    async def test_media_response_uses_negotiated_binary_chunks(self):
        frames = []

        class Socket:
            async def send_json(self, value):
                frames.append(value)

            async def send_bytes(self, value):
                frames.append(value)

        async def resolve(_):
            return "image/png", b"abc"

        client = KiraClient("http://localhost", "test", ["a"], None, resolve_image=resolve)
        request_id = uuid.uuid4()
        await client._media(Socket(), {"request_id": str(request_id), "max_bytes": 10},
                            {"max_image_bytes": 10, "max_chunk_bytes": 2})
        self.assertEqual(frames[0]["type"], "media.begin")
        self.assertEqual(frames[1:3], [
            request_id.bytes + struct.pack(">I", 0) + b"ab",
            request_id.bytes + struct.pack(">I", 1) + b"c",
        ])
        self.assertEqual(frames[3]["type"], "media.end")

    async def test_original_attachment_requires_negotiation_and_current_authority(self):
        frames, checks, resolved = [], [], []

        class Socket:
            async def send_json(self, value):
                frames.append(value)

            async def send_bytes(self, value):
                frames.append(value)

        async def authorize(check):
            checks.append(check)
            return {"allowed": True, "revision": "current"}

        async def resolve(request):
            resolved.append(request)
            return None, b"\x00\xff"

        client = KiraClient("http://localhost", "test", ["bot"], None, resolve_attachment=resolve,
                            authorization={"version": 1}, authorize=authorize)
        scope = {"client_id": "adapter", "account": "bot", "conversation": "room"}
        request_id = uuid.uuid4()
        request = dict(kind="attachment", request_id=str(request_id), account="bot", conversation="room",
                       external_event_id="post", part_index=2, media_ref="opaque", max_bytes=8,
                       authorization=dict(origin=scope, actors=["user"], revision="old"))
        limits = dict(max_attachment_bytes=8, max_chunk_bytes=4)
        await client._media(Socket(), request, limits)
        self.assertEqual((checks, resolved, frames), ([], [], []))
        limits["attachments"] = True
        await client._media(Socket(), request, limits)
        self.assertEqual(resolved, [])
        self.assertEqual(frames.pop()["type"], "media.error")
        request["authorization"]["revision"] = "current"
        await client._media(Socket(), request, limits)
        self.assertEqual(checks[-1]["operation"], "media.fetch")
        self.assertEqual(checks[-1]["target"], scope)
        self.assertEqual(resolved, [request])
        self.assertEqual(frames[0]["size_bytes"], 2)
        self.assertEqual(frames[1], request_id.bytes + struct.pack(">I", 0) + b"\x00\xff")

    async def test_uncertain_action_waits_for_core_timeout(self):
        frames = []

        class Socket:
            async def send_json(self, value):
                frames.append(value)

        async def unknown(*_):
            raise TimeoutError()

        async def rejected(*_):
            raise PlatformRejected()

        action = {"action_id": 42, "tool": "message.send", "account": "a",
                  "conversation": "room", "arguments": {"text": "hello"}}
        client = KiraClient("http://localhost", "test", ["a"], unknown)
        await client._action(None, Socket(), action)
        self.assertEqual(frames, [])
        client.send_message = rejected
        await client._action(None, Socket(), action)
        self.assertEqual(frames, [{"type": "result", "action_id": 42, "ok": False}])


class ReplyMedia(unittest.IsolatedAsyncioTestCase):
    async def test_opt_in_voice_or_fallback_only_before_platform_call(self):
        from unittest.mock import AsyncMock
        voice = AsyncMock(return_value="v1")
        text = AsyncMock(return_value="t1")
        client = KiraClient("http://localhost", "test", ["bot"], text, send_voice=voice)
        self.assertTrue(chat_message("bot", "one", "e", "me", [], prefer_voice=True)["prefer_voice"])
        item = {"mime": "audio/mpeg", "size_bytes": 3, "download_path": "/v1/files/" + str(uuid.uuid4())}
        action = {"tool": "message.send", "account": "bot", "conversation": "one", "action_id": 12,
                  "arguments": {"voice": item, "text": "hello"}}
        socket = AsyncMock()
        client._reply_bytes = AsyncMock(return_value=b"mp3")
        await client._action(None, socket, action)
        args = voice.await_args.args
        self.assertEqual(args[3], b"mp3")
        self.assertNotIn("download_path", args[2]["voice"])
        self.assertEqual(socket.send_json.await_args.args[0]["data"], {"media_delivered": True, "message_id": "v1"})
        voice.side_effect = TimeoutError()
        await client._action(None, socket, action)
        text.assert_not_called()
        socket.send_json.assert_awaited_once()
        client._reply_bytes.side_effect = TimeoutError()
        await client._action(None, socket, action)
        text.assert_awaited_once_with("bot", "one", "hello", 12)
        self.assertEqual(socket.send_json.await_args.args[0]["data"], {"media_delivered": False, "message_id": "t1"})


class ConfigCallbacks(unittest.IsolatedAsyncioTestCase):
    async def test_demo_preserves_other_scopes_and_detects_conflicts(self):
        import json
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from config_demo import DemoConfig
        from kira_client import ConfigRejected

        with TemporaryDirectory() as folder:
            path = Path(folder) / "settings.json"
            path.write_text('{"private":42}')
            handler = DemoConfig(path)
            first = await handler.read(None)
            rev = await handler.patch(None, first["revision"], {"delivery.images": False})
            with self.assertRaises(ConfigRejected):
                await handler.patch("bot", first["revision"], {"rooms": ["stale"]})
            with self.assertRaises(ConfigRejected):
                await handler.patch(None, rev, {"delivery.max_images": 7})
            with self.assertRaises(ConfigRejected):
                await handler.patch(None, rev, {"private": 0})
            await handler.patch("bot", rev, {"rooms": ["work"]})
            data = json.loads(path.read_text())
            self.assertEqual(data, {"private":42, "instance":{"delivery.images":False},
                                    "accounts":{"bot":{"rooms":["work"]}}})


if __name__ == "__main__":
    unittest.main()
