"""Configuration-only example. Run with KIRA_ADAPTER_TOKEN set and a local JSON file path."""
import asyncio
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile

from kira_client import ConfigRejected, KiraClient


class DemoConfig:
    scopes = ("instance", "account")

    def __init__(self, path):
        self.path = Path(path)
        self.lock = asyncio.Lock()

    def _load(self):
        try:
            raw = self.path.read_bytes()
        except FileNotFoundError:
            raw = b"{}"
        return json.loads(raw), hashlib.sha256(raw).hexdigest()

    @staticmethod
    def _fields(account):
        if account is None:
            return [
                dict(path="delivery.images", title="接收图片", type="boolean", default=True,
                     description="关闭后只转发图片摘要。"),
                dict(path="delivery.max_images", title="单条消息图片上限", type="integer",
                     min=1, max=8, unit="张", default=3, show_if={"path":"delivery.images","equals":True}),
                dict(path="delivery.mode", title="消息节奏", type="string", default="conversational",
                     choices=[dict(value="conversational",label="自然对话"),dict(value="immediate",label="即时响应")]),
            ]
        return [
            dict(path="rooms", title="允许的会话", type="array", default=[]),
            dict(path="roles", title="成员权限", type="table", default=[], columns=[
                dict(key="actor", title="用户 ID", type="string"),
                dict(key="role", title="角色", type="string", choices=[
                    dict(value="user",label="用户"),dict(value="admin",label="管理员")])]),
        ]

    @staticmethod
    def _scope(doc, account):
        return doc.setdefault("instance", {}) if account is None else doc.setdefault("accounts", {}).setdefault(account, {})

    async def read(self, account):
        async with self.lock:
            doc, revision = await asyncio.to_thread(self._load)
        settings = self._scope(doc, account)
        fields = [dict(f, reload="hot", value=settings.get(f["path"], f["default"])) for f in self._fields(account)]
        group = dict(id="general", title="消息投递" if account is None else "账号设置", fields=fields)
        return dict(revision=revision, groups=[group])

    def _update(self, account, revision, changes):
        doc, current = self._load()
        if current != revision:
            raise ConfigRejected("stale_config")
        fields = {f["path"]: f for f in self._fields(account)}
        if not isinstance(changes, dict) or not changes or not changes.keys() <= fields.keys():
            raise ConfigRejected("invalid_field")
        settings = self._scope(doc, account)
        settings.update(changes)
        for key, value in changes.items():
            match key:
                case "delivery.images":
                    valid = type(value) is bool
                case "delivery.max_images":
                    valid = settings.get("delivery.images", True) and type(value) is int and 1 <= value <= 8
                case "delivery.mode":
                    valid = value in ("conversational", "immediate")
                case "rooms":
                    valid = isinstance(value, list) and len(value) <= 64 and all(
                        isinstance(room, str) and room.strip() and len(room.encode()) <= 4096 for room in value)
                case "roles":
                    valid = isinstance(value, list) and len(value) <= 64 and all(
                        isinstance(row, dict) and row.keys() == {"actor","role"}
                        and isinstance(row["actor"], str) and row["actor"].strip() and len(row["actor"].encode()) <= 4096
                        and row["role"] in ("user","admin") for row in value)
                case _:
                    valid = False
            if not valid:
                raise ConfigRejected("invalid_value", key)
        raw = json.dumps(doc, ensure_ascii=False, indent=2).encode()
        with tempfile.NamedTemporaryFile(dir=self.path.parent, delete=False) as tmp:
            try:
                tmp.write(raw)
                tmp.flush()
                os.fsync(tmp.fileno())
                tmp.close()
                if self._load()[1] != revision:
                    raise ConfigRejected("stale_config")
                os.replace(tmp.name, self.path)
            finally:
                Path(tmp.name).unlink(missing_ok=True)
        return hashlib.sha256(raw).hexdigest()

    async def patch(self, account, revision, changes):
        async with self.lock:
            return await asyncio.to_thread(self._update, account, revision, changes)


async def idle():
    await asyncio.Event().wait()
    yield  # No chat events in this example.


async def main():
    client = KiraClient(os.environ.get("KIRA_BASE_URL", "http://127.0.0.1:4710"),
                        os.environ["KIRA_ADAPTER_TOKEN"], ["bot", "other"], None,
                        adapter_config=DemoConfig(sys.argv[1]))
    await client.run(idle())


if __name__ == "__main__":
    asyncio.run(main())
