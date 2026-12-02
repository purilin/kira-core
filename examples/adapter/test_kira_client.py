import struct
import unittest
import uuid
from kira_client import KiraClient, PlatformRejected, event_key, chat_message, interaction


class AdapterMapping(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
