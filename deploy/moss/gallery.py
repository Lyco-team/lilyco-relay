"""Persistent gallery metadata for generated and administrator-uploaded images."""

import base64
import binascii
import io
import json
import os
import re
import secrets
import tempfile
import threading
import time

from PIL import Image, UnidentifiedImageError


MAX_UPLOAD_BYTES = 8 * 1024 * 1024
MAX_IMAGE_PIXELS = 16_000_000
IMAGE_PATH = re.compile(r"/moss/outputs/[a-zA-Z0-9_-]+\.(?:png|jpg|jpeg|webp)\Z")


class Gallery:
    def __init__(self, data_dir, output_dir):
        self.path = data_dir / "gallery.json"
        self.output_dir = output_dir
        self.lock = threading.Lock()
        self.entries = json.loads(self.path.read_text(encoding="utf-8")) if self.path.exists() else {}

    def _commit(self, entries):
        temp = tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=self.path.parent, delete=False)
        try:
            with temp:
                json.dump(entries, temp, ensure_ascii=False)
                temp.flush()
                os.fsync(temp.fileno())
            os.replace(temp.name, self.path)
            self.entries = entries
        finally:
            if os.path.exists(temp.name):
                os.unlink(temp.name)

    def import_generated(self, jobs):
        with self.lock:
            updated = self.entries.copy()
            for job in jobs:
                jid = job.get("id")
                image_url = job.get("image_url") or ""
                if not jid or jid in updated or job.get("status") != "done" or not IMAGE_PATH.fullmatch(image_url):
                    continue
                updated[jid] = {
                    **job, "title": "", "description": "", "hidden": False, "source": "generated"
                }
            if len(updated) != len(self.entries):
                self._commit(updated)

    def list(self, *, admin=False, query="", page=1):
        needle = query.casefold()
        with self.lock:
            items = sorted(self.entries.values(),
                           key=lambda row: row.get("finished_at") or row["created_at"], reverse=True)
            items = [row.copy() for row in items if (admin or not row["hidden"]) and
                     (not needle or any(needle in row.get(field, "").casefold()
                                        for field in ("title", "description", "prompt", "id")))]
        offset = (page - 1) * 24
        return items[offset:offset + 24], len(items)

    @staticmethod
    def fields(data, create=False):
        fields = {}
        for field, limit in (("title", 120), ("description", 1000)):
            if field in data:
                value = data[field]
                if not isinstance(value, str) or len(value.strip()) > limit:
                    raise ValueError(f"{field} exceeds its allowed length")
                fields[field] = value.strip()
        if create and not fields.get("title"):
            raise ValueError("请填写标题")
        if "hidden" in data:
            if not isinstance(data["hidden"], bool):
                raise ValueError("hidden must be a boolean")
            fields["hidden"] = data["hidden"]
        return fields

    def upload(self, data):
        details = self.fields(data, create=True)
        try:
            payload = base64.b64decode(data.get("image_base64", ""), validate=True)
            if not 0 < len(payload) <= MAX_UPLOAD_BYTES:
                raise ValueError("请上传 8 MiB 以内的图片")
            with Image.open(io.BytesIO(payload)) as image:
                width, height = image.size
                if image.format not in {"JPEG", "PNG", "WEBP"} or width * height > MAX_IMAGE_PIXELS:
                    raise ValueError("支持 PNG、JPEG、WebP，最多 1600 万像素")
                frame = image.convert("RGB")
        except (TypeError, binascii.Error, UnidentifiedImageError, OSError, Image.DecompressionBombError) as exc:
            raise ValueError("图片文件无法读取") from exc

        now = time.time()
        jid = f"gallery-{secrets.token_hex(12)}"
        name = f"{jid}.jpg"
        item = {
            "id": jid, "title": details["title"], "description": details.get("description", ""),
            "hidden": details.get("hidden", False), "source": "uploaded", "status": "done",
            "prompt": details["title"], "image_url": f"/moss/outputs/{name}",
            "width": width, "height": height, "steps": 0, "guidance_scale": 0,
            "seed": -1, "created_at": now, "finished_at": now,
        }
        path = self.output_dir / name
        try:
            frame.save(path, format="JPEG", quality=92)
            path.chmod(0o644)
            with self.lock:
                self._commit({**self.entries, jid: item})
        except Exception:
            path.unlink(missing_ok=True)
            raise
        return item

    def update(self, jid, data):
        fields = self.fields(data)
        with self.lock:
            item = self.entries.get(jid)
            if item is None:
                return None
            updated = {**item, **fields}
            self._commit({**self.entries, jid: updated})
        return updated


def gallery_item(item, public_job):
    """Keep the old gallery contract for clients that preview generated jobs."""
    return {**public_job(item), "title": item["title"], "description": item["description"],
            "hidden": item["hidden"], "source": item["source"]}
