#!/usr/bin/env python3
import base64
import json
import os
import re
import secrets
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from gallery import Gallery, gallery_item

HOST = os.environ.get("MOSS_HOST", "127.0.0.1")
PORT = int(os.environ.get("MOSS_PORT", "4720"))
DATA_DIR = Path(os.environ.get("MOSS_DATA_DIR", "/opt/lain42-moss-broker"))
OUT_DIR = Path(os.environ.get("MOSS_OUT_DIR", "/var/www/studio/moss/outputs"))
TOKEN_FILE = DATA_DIR / "worker.token"
RELAY_KEY_FILE = DATA_DIR / "relay.key"
STATE_FILE = DATA_DIR / "state.json"
RELAY_CHAT_URL = os.environ.get("MOSS_RELAY_CHAT_URL", "https://dev.lain42.top/relay/v1/chat/completions")
VISION_MODEL = os.environ.get("MOSS_VISION_MODEL", "free:gemini-2.5-flash")

DATA_DIR.mkdir(parents=True, exist_ok=True)
OUT_DIR.mkdir(parents=True, exist_ok=True)
WORKER_TOKEN = TOKEN_FILE.read_text(encoding="utf-8").strip()


def get_relay_key():
    if os.environ.get("MOSS_RELAY_KEY"):
        return os.environ["MOSS_RELAY_KEY"].strip()
    if RELAY_KEY_FILE.exists():
        return RELAY_KEY_FILE.read_text(encoding="utf-8").strip()
    return ""


def shrink_image_bytes(raw_bytes, fallback_mime="image/jpeg"):
    try:
        import io
        from PIL import Image
        im = Image.open(io.BytesIO(raw_bytes)).convert("RGB")
        im.thumbnail((1024, 1024))
        buf = io.BytesIO()
        im.save(buf, format="JPEG", quality=85)
        return "image/jpeg", buf.getvalue()
    except Exception:
        return fallback_mime, raw_bytes


def call_reverse_prompt(data_url, style="moss_cn"):
    key = get_relay_key()
    if not key:
        raise RuntimeError("relay.key not configured on broker")
    style_hint = {
        "moss_cn": (
            "你是顶级 AI 绘画提示词反推专家，专门为 OpenMOSS MOSS-Image-SFT（擅长超长中文自然语言与精细二次元插画）编写反推提示词。"
            "请仔细观察图片，直接输出一段可直接用于生图的极高还原度中文提示词正文（禁止输出任何寒暄、标题、序号或解释）。"
            "必须精细覆盖：1) 画风与渲染质感（赛璐璐/厚涂/线条/色彩饱和度）；2) 镜头视角与景别构图；"
            "3) 人物外观细节（发型发色、耳尾配饰、瞳色表情、姿态手势、服饰分层与材质）；"
            "4) 前景/中景/远景场景元素与建筑植被交通工具；5) 光影方向、色散光斑、丁达尔光与整体氛围。"
        ),
        "anime_tags": (
            "请仔细观察图片，输出适合 MOSS-Image-SFT / 开源二次元模型复刻的「中文精细描述 + 关键二次元画质/光影英文标签」混合提示词。"
            "直接输出纯提示词正文，不要加任何寒暄或解释。"
        ),
        "style_remix": (
            "请提取这张图片最惊艳的画风笔触、镜头构图、色彩搭配、光影色散与质感细节，"
            "输出一段高完成度的中文提示词用于二次元插画复刻与二创。直接输出纯提示词正文，不要任何多余说明。"
        ),
    }.get(style, "请用精细的中文自然语言反推这张图片的 AI 生图提示词，直接输出提示词正文。")

    payload = {
        "model": VISION_MODEL,
        "messages": [
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": style_hint},
                    {"type": "image_url", "image_url": {"url": data_url}},
                ],
            }
        ],
        "max_tokens": 1024,
    }
    req = urllib.request.Request(
        RELAY_CHAT_URL,
        data=json.dumps(payload).encode("utf-8"),
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {key}",
            "User-Agent": "lain42-moss-broker/1.0",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=45) as resp:
            res = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace")[:260]
        raise RuntimeError(f"HTTP {e.code}: {detail}")
    content = (res.get("choices") or [{}])[0].get("message", {}).get("content", "")
    if isinstance(content, list):
        content = "".join(p.get("text", "") for p in content if isinstance(p, dict))
    return str(content).strip()

LOCK = threading.Condition()
WORKERS = {}
JOBS = {}
JOB_ORDER = []
MAX_JOBS = 120
GALLERY_KEY_FILE = DATA_DIR / "gallery-admin.key"
GALLERY = Gallery(DATA_DIR, OUT_DIR)
STARTED_AT = time.time()
WORKER_LEASE_SECONDS = 180
MAX_ATTEMPTS = 2
GENERATION_ID = re.compile(r"moss-[0-9]+-[0-9a-f]{8}\Z")


def load_state():
    if not STATE_FILE.exists():
        return
    try:
        data = json.loads(STATE_FILE.read_text(encoding="utf-8"))
        for j in data.get("jobs", []):
            if j.get("status") == "done":
                j.pop("error", None)
            JOBS[j["id"]] = j
            JOB_ORDER.append(j["id"])
    except Exception:
        pass


def recover_abandoned_jobs():
    """Called with LOCK. Give a worker time to reconnect to the same job after a restart."""
    now = time.time()
    changed = False
    for job in JOBS.values():
        if job.get("status") != "running":
            continue
        active_at = max(STARTED_AT, job.get("started_at", 0), job.get("last_progress_at", 0))
        if now - active_at < WORKER_LEASE_SECONDS:
            continue
        if job.get("attempt", 1) >= MAX_ATTEMPTS:
            job.update(status="error", error="GPU 节点长时间无响应，请重试", finished_at=now)
        else:
            for field in ("worker_id", "worker_gpu", "started_at", "last_progress_at"):
                job.pop(field, None)
            job.update(status="queued", progress=0, progress_text="GPU 节点失联，正在重新排队")
        changed = True
    if changed:
        save_state()
        LOCK.notify_all()


def save_state():
    try:
        items = [JOBS[jid] for jid in JOB_ORDER[-MAX_JOBS:] if jid in JOBS]
        tmp = STATE_FILE.with_suffix(".tmp")
        tmp.write_text(json.dumps({"jobs": items}, ensure_ascii=False, indent=2), encoding="utf-8")
        tmp.replace(STATE_FILE)
    except Exception:
        pass


def active_workers():
    now = time.time()
    out = []
    stale = []
    for wid, w in WORKERS.items():
        if now - w.get("last_seen", 0) > 75:
            stale.append(wid)
            continue
        out.append({
            "id": wid,
            "provider": w.get("provider", "gpu"),
            "gpu": w.get("gpu", "unknown"),
            "vram_gb": w.get("vram_gb", 0),
            "model": w.get("model", "OpenMOSS-Team/MOSS-Image-SFT"),
            "state": w.get("state", "idle"),
            "jobs_done": w.get("jobs_done", 0),
            "uptime_s": int(now - w.get("started_at", now)),
            "last_seen_ago_s": int(now - w.get("last_seen", now)),
        })
    for wid in stale:
        WORKERS.pop(wid, None)
    return out


def public_job(j):
    return {
        "id": j["id"],
        "status": j["status"],
        "prompt": j["prompt"],
        "negative_prompt": j.get("negative_prompt", ""),
        "width": j["width"],
        "height": j["height"],
        "steps": j["steps"],
        "guidance_scale": j["guidance_scale"],
        "seed": j["seed"],
        "preset": j.get("preset", ""),
        "progress": j.get("progress", 0),
        "progress_text": j.get("progress_text", ""),
        "worker_id": j.get("worker_id"),
        "worker_gpu": j.get("worker_gpu"),
        "image_url": j.get("image_url"),
        "elapsed_s": j.get("elapsed_s"),
        "error": j.get("error"),
        "created_at": j["created_at"],
        "finished_at": j.get("finished_at"),
    }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def _send_json(self, code, obj):
        body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Headers", "Content-Type, Authorization")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, PATCH, DELETE, OPTIONS")
        self.end_headers()
        self.wfile.write(body)

    def _read_json(self, max_bytes=32 * 1024 * 1024):
        try:
            cl = int(self.headers.get("Content-Length", "0") or "0")
        except ValueError:
            self.close_connection = True
            return None
        if cl <= 0 or cl > max_bytes:
            self.close_connection = True
            return None
        raw = self.rfile.read(cl)
        try:
            return json.loads(raw.decode("utf-8"))
        except Exception:
            return None

    def _check_worker(self):
        auth = self.headers.get("Authorization", "")
        if auth.startswith("Bearer "):
            tok = auth[7:].strip()
            if secrets.compare_digest(tok, WORKER_TOKEN):
                return True
        self._send_json(401, {"ok": False, "error": "unauthorized worker"})
        return False

    def _check_gallery_admin(self):
        try:
            expected = GALLERY_KEY_FILE.read_text(encoding="ascii").strip()
        except OSError:
            self._send_json(503, {"ok": False, "error": "画廊管理暂不可用"})
            return False
        scheme, _, token = self.headers.get("Authorization", "").partition(" ")
        if scheme == "Bearer" and len(expected) == 64 and len(token) == 64 and secrets.compare_digest(token.encode(), expected.encode()):
            return True
        self.close_connection = True
        self._send_json(401, {"ok": False, "error": "请提供有效的 Relay 管理密钥"})
        return False

    def _gallery_edit(self, delete=False):
        path = urllib.parse.urlparse(self.path).path.removeprefix("/api/moss")
        match = re.fullmatch(r"/admin/gallery/([a-z0-9-]{1,48})", path)
        if not match:
            self._send_json(404, {"ok": False, "error": "not found"})
            return
        if not self._check_gallery_admin():
            return
        body = {"hidden": True} if delete else self._read_json(8 * 1024)
        if not isinstance(body, dict):
            self._send_json(400, {"ok": False, "error": "无法读取画廊条目"})
            return
        try:
            item = GALLERY.update(match[1], body)
        except ValueError as exc:
            self._send_json(400, {"ok": False, "error": str(exc)})
            return
        if item is None:
            self._send_json(404, {"ok": False, "error": "画廊条目不存在"})
            return
        self._send_json(200, {"ok": True, "item": gallery_item(item, public_job)})

    def do_PATCH(self):
        self._gallery_edit()

    def do_DELETE(self):
        self._gallery_edit(delete=True)

    def do_OPTIONS(self):
        self._send_json(200, {"ok": True})

    def do_GET(self):
        url = urllib.parse.urlparse(self.path)
        path = url.path
        short_path = path.removeprefix("/api/moss")
        if short_path in ("/gallery", "/admin/gallery"):
            admin = short_path == "/admin/gallery"
            if admin and not self._check_gallery_admin():
                return
            params = urllib.parse.parse_qs(url.query)
            try:
                page = max(1, int(params.get("page", ["1"])[0]))
            except ValueError:
                self._send_json(400, {"ok": False, "error": "无效页码"})
                return
            query = params.get("q", [""])[0][:120]
            items, total = GALLERY.list(admin=admin, query=query, page=page)
            self._send_json(200, {"ok": True, "items": [gallery_item(item, public_job) for item in items],
                                  "total": total, "page": page, "page_size": 24})
            return
        if path in ("/v1/models", "/api/moss/v1/models"):
            self._send_json(200, {
                "object": "list",
                "data": [
                    {
                        "id": "moss-image-sft",
                        "object": "model",
                        "created": 1795590000,
                        "owned_by": "OpenMOSS-Team",
                    },
                    {
                        "id": "free:moss-image-sft",
                        "object": "model",
                        "created": 1795590000,
                        "owned_by": "OpenMOSS-Team",
                    },
                ],
            })
            return

        if path in ("/status", "/health", "/api/moss/status"):
            with LOCK:
                recover_abandoned_jobs()
                workers = active_workers()
                queued = sum(1 for j in JOBS.values() if j["status"] == "queued")
                running = sum(1 for j in JOBS.values() if j["status"] == "running")
                done = sum(1 for j in JOBS.values() if j["status"] == "done")
            self._send_json(200, {
                "ok": True,
                "model": "OpenMOSS-Team/MOSS-Image-SFT",
                "workers_online": len(workers),
                "workers": workers,
                "queue": {"queued": queued, "running": running, "done": done},
            })
            return

        if path.startswith("/jobs/") or path.startswith("/api/moss/jobs/"):
            jid = path.rstrip("/").split("/")[-1]
            with LOCK:
                recover_abandoned_jobs()
                j = JOBS.get(jid)
                if not j:
                    self._send_json(404, {"ok": False, "error": "job not found"})
                    return
                pos = 0
                if j["status"] == "queued":
                    qids = [k for k in JOB_ORDER if k in JOBS and JOBS[k]["status"] == "queued"]
                    pos = qids.index(jid) + 1 if jid in qids else 0
                res = public_job(j)
                res["queue_position"] = pos
            self._send_json(200, {"ok": True, "job": res})
            return

        self._send_json(404, {"ok": False, "error": "not found"})

    def do_POST(self):
        path = urllib.parse.urlparse(self.path).path
        if path.removeprefix("/api/moss") == "/admin/gallery":
            if not self._check_gallery_admin():
                return
            body = self._read_json(12 * 1024 * 1024)
            if not isinstance(body, dict):
                self._send_json(400, {"ok": False, "error": "无法读取上传的图片"})
                return
            try:
                item = GALLERY.upload(body)
            except ValueError as exc:
                self._send_json(400, {"ok": False, "error": str(exc)})
                return
            self._send_json(201, {"ok": True, "item": gallery_item(item, public_job)})
            return

        if path in ("/reverse-prompt", "/api/moss/reverse-prompt"):
            body = self._read_json(12 * 1024 * 1024)
            if not body:
                self._send_json(400, {"ok": False, "error": "invalid JSON body"})
                return
            style = str(body.get("style", "moss_cn")).strip()
            img_b64 = str(body.get("image_base64", "")).strip()
            img_url = str(body.get("image_url", "")).strip()
            data_url = ""

            if img_b64:
                raw_b64 = img_b64.split(",", 1)[1] if img_b64.startswith("data:image/") and "," in img_b64 else img_b64
                mime = str(body.get("mime", "image/jpeg")).strip()
                if img_b64.startswith("data:") and ";" in img_b64:
                    mime = img_b64[5:].split(";", 1)[0]
                try:
                    raw_bytes = base64.b64decode(raw_b64)
                    ct, raw_bytes = shrink_image_bytes(raw_bytes, mime)
                    data_url = f"data:{ct};base64,{base64.b64encode(raw_bytes).decode('ascii')}"
                except Exception as e:
                    self._send_json(400, {"ok": False, "error": f"图片解码失败: {e}"})
                    return
            elif img_url:
                p = urllib.parse.urlparse(img_url)
                host = (p.hostname or "").lower()
                if p.scheme not in ("http", "https") or not host or host in ("localhost", "127.0.0.1", "::1") or host.startswith(("10.", "192.168.", "172.16.", "169.254.")):
                    self._send_json(400, {"ok": False, "error": "invalid or disallowed image_url"})
                    return
                try:
                    headers = {"User-Agent": "Mozilla/5.0"}
                    if "hdslb.com" in host or "bilibili.com" in host:
                        headers["Referer"] = "https://www.bilibili.com/"
                    req = urllib.request.Request(img_url, headers=headers)
                    with urllib.request.urlopen(req, timeout=15) as r:
                        raw = r.read(12 * 1024 * 1024)
                        ct = r.headers.get("Content-Type", "image/jpeg").split(";")[0].strip()
                        if not ct.startswith("image/"):
                            ct = "image/jpeg"
                    ct, raw = shrink_image_bytes(raw, ct)
                    data_url = f"data:{ct};base64,{base64.b64encode(raw).decode('ascii')}"
                except Exception as e:
                    self._send_json(400, {"ok": False, "error": f"抓图失败: {e}"})
                    return
            else:
                self._send_json(400, {"ok": False, "error": "请上传图片或提供 image_url"})
                return

            try:
                t0 = time.time()
                prompt = call_reverse_prompt(data_url, style=style)
                if not prompt:
                    raise RuntimeError("vision model returned empty prompt")
                self._send_json(200, {
                    "ok": True,
                    "prompt": prompt,
                    "model": VISION_MODEL,
                    "elapsed_s": round(time.time() - t0, 2),
                })
            except Exception as e:
                self._send_json(502, {"ok": False, "error": f"反推失败: {e}"})
            return

        if path in ("/v1/images/generations", "/api/moss/v1/images/generations"):
            body = self._read_json(128 * 1024)
            if not body or not str(body.get("prompt", "")).strip():
                self._send_json(400, {"error": {"message": "prompt is required", "type": "invalid_request_error"}})
                return
            prompt = str(body["prompt"]).strip()[:4000]
            neg = str(body.get("negative_prompt", "")).strip()[:1000]
            size = str(body.get("size", "768x1024")).lower().strip()
            try:
                sw, sh = size.split("x", 1)
                w = max(512, min(1280, int(sw) // 16 * 16))
                h = max(512, min(1280, int(sh) // 16 * 16))
            except Exception:
                w, h = 768, 1024
            steps = max(12, min(50, int(body.get("steps", 24))))
            cfg = max(1.0, min(8.0, float(body.get("guidance_scale", 3.0))))
            raw_seed = body.get("seed", -1)
            seed = int(raw_seed) if raw_seed is not None and int(raw_seed) >= 0 else secrets.randbelow(2**31 - 1)
            resp_fmt = str(body.get("response_format", "url")).lower().strip()

            jid = f"moss-{int(time.time())}-{secrets.token_hex(4)}"
            job = {
                "id": jid,
                "status": "queued",
                "prompt": prompt,
                "negative_prompt": neg,
                "width": w,
                "height": h,
                "steps": steps,
                "guidance_scale": cfg,
                "seed": seed,
                "preset": "openai-relay",
                "progress": 0,
                "progress_text": "等待 GPU 算力节点接单...",
                "created_at": time.time(),
            }
            with LOCK:
                if len(active_workers()) == 0:
                    self._send_json(503, {"error": {"message": "No MOSS-Image GPU worker online right now", "type": "service_unavailable"}})
                    return
                JOBS[jid] = job
                JOB_ORDER.append(jid)
                if len(JOB_ORDER) > MAX_JOBS:
                    old = JOB_ORDER.pop(0)
                    JOBS.pop(old, None)
                save_state()
                LOCK.notify_all()

                deadline = time.time() + 270
                while True:
                    cur = JOBS.get(jid)
                    if not cur or cur["status"] in ("done", "error"):
                        break
                    rem = deadline - time.time()
                    if rem <= 0:
                        break
                    LOCK.wait(timeout=min(5.0, rem))
                final = dict(JOBS.get(jid) or {})

            if final.get("status") != "done" or not final.get("image_url"):
                err = final.get("error") or "Generation timed out waiting for GPU worker"
                self._send_json(502, {"error": {"message": err, "type": "upstream_error"}})
                return

            full_url = f"https://lain42.top{final['image_url']}"
            item = {"revised_prompt": prompt}
            if resp_fmt == "b64_json":
                fname = final["image_url"].split("/")[-1]
                item["b64_json"] = base64.b64encode((OUT_DIR / fname).read_bytes()).decode("ascii")
            else:
                item["url"] = full_url
            self._send_json(200, {"created": int(time.time()), "data": [item]})
            return

        if path in ("/jobs", "/api/moss/jobs"):
            body = self._read_json(128 * 1024)
            if not body or not str(body.get("prompt", "")).strip():
                self._send_json(400, {"ok": False, "error": "prompt is required"})
                return
            prompt = str(body["prompt"]).strip()[:4000]
            neg = str(body.get("negative_prompt", "")).strip()[:1000]
            w = max(512, min(1280, int(body.get("width", 768)) // 16 * 16))
            h = max(512, min(1280, int(body.get("height", 1024)) // 16 * 16))
            steps = max(12, min(50, int(body.get("steps", 28))))
            cfg = max(1.0, min(8.0, float(body.get("guidance_scale", 3.0))))
            raw_seed = body.get("seed", -1)
            seed = int(raw_seed) if raw_seed is not None and int(raw_seed) >= 0 else secrets.randbelow(2**31 - 1)
            preset = str(body.get("preset", ""))[:64]

            jid = f"moss-{int(time.time())}-{secrets.token_hex(4)}"
            job = {
                "id": jid,
                "status": "queued",
                "prompt": prompt,
                "negative_prompt": neg,
                "width": w,
                "height": h,
                "steps": steps,
                "guidance_scale": cfg,
                "seed": seed,
                "preset": preset,
                "progress": 0,
                "progress_text": "等待 GPU 算力节点接单...",
                "created_at": time.time(),
            }
            with LOCK:
                JOBS[jid] = job
                JOB_ORDER.append(jid)
                if len(JOB_ORDER) > MAX_JOBS:
                    old = JOB_ORDER.pop(0)
                    JOBS.pop(old, None)
                save_state()
                LOCK.notify_all()
                workers_online = len(active_workers())
            self._send_json(200, {"ok": True, "job": public_job(job), "workers_online": workers_online})
            return

        if path in ("/worker/heartbeat", "/api/moss/worker/heartbeat"):
            if not self._check_worker():
                return
            body = self._read_json(64 * 1024) or {}
            wid = str(body.get("worker_id", "gpu-worker"))[:64]
            now = time.time()
            with LOCK:
                w = WORKERS.get(wid, {"started_at": now, "jobs_done": 0})
                w.update({
                    "provider": str(body.get("provider", w.get("provider", "kaggle")))[:32],
                    "gpu": str(body.get("gpu", w.get("gpu", "GPU")))[:96],
                    "vram_gb": float(body.get("vram_gb", w.get("vram_gb", 0))),
                    "model": str(body.get("model", w.get("model", "OpenMOSS-Team/MOSS-Image-SFT")))[:96],
                    "state": str(body.get("state", "idle"))[:32],
                    "last_seen": now,
                })
                WORKERS[wid] = w
            self._send_json(200, {"ok": True})
            return

        if path in ("/worker/claim", "/api/moss/worker/claim"):
            if not self._check_worker():
                return
            body = self._read_json(64 * 1024) or {}
            wid = str(body.get("worker_id", "gpu-worker"))[:64]
            wait_s = max(1, min(25, int(body.get("wait_s", 20))))
            deadline = time.time() + wait_s
            claimed = None
            with LOCK:
                now = time.time()
                w = WORKERS.get(wid, {"started_at": now, "jobs_done": 0})
                w.update({
                    "provider": str(body.get("provider", w.get("provider", "kaggle")))[:32],
                    "gpu": str(body.get("gpu", w.get("gpu", "GPU")))[:96],
                    "vram_gb": float(body.get("vram_gb", w.get("vram_gb", 0))),
                    "model": str(body.get("model", w.get("model", "OpenMOSS-Team/MOSS-Image-SFT")))[:96],
                    "state": "idle",
                    "last_seen": now,
                })
                WORKERS[wid] = w

                while True:
                    recover_abandoned_jobs()
                    for jid in JOB_ORDER:
                        j = JOBS.get(jid)
                        if j and j["status"] == "queued":
                            j["status"] = "running"
                            j["worker_id"] = wid
                            j["worker_gpu"] = w["gpu"]
                            j["started_at"] = time.time()
                            j["attempt"] = j.get("attempt", 0) + 1
                            j["progress"] = 5
                            j["progress_text"] = f"已由 {w['gpu']} 接单，正在编码 Prompt..."
                            w["state"] = "running"
                            w["last_seen"] = time.time()
                            claimed = public_job(j)
                            save_state()
                            break
                    if claimed is not None:
                        break
                    rem = deadline - time.time()
                    if rem <= 0:
                        break
                    LOCK.wait(timeout=rem)
            self._send_json(200, {"ok": True, "job": claimed})
            return

        if path in ("/worker/progress", "/api/moss/worker/progress"):
            if not self._check_worker():
                return
            body = self._read_json(64 * 1024) or {}
            jid = str(body.get("job_id", ""))
            wid = str(body.get("worker_id", ""))
            with LOCK:
                if wid in WORKERS:
                    WORKERS[wid]["last_seen"] = time.time()
                j = JOBS.get(jid)
                if j and j["status"] == "running" and j.get("worker_id") == wid:
                    now = time.time()
                    previous = j.get("last_progress_at", 0)
                    j["last_progress_at"] = now
                    j["progress"] = max(0, min(99, int(body.get("progress", j.get("progress", 0)))))
                    if body.get("progress_text"):
                        j["progress_text"] = str(body["progress_text"])[:160]
                    if int(previous // 15) != int(now // 15):
                        save_state()
            self._send_json(200, {"ok": True})
            return

        if path in ("/worker/complete", "/api/moss/worker/complete"):
            if not self._check_worker():
                return
            body = self._read_json(32 * 1024 * 1024) or {}
            jid = str(body.get("job_id", ""))
            wid = str(body.get("worker_id", ""))
            img_b64 = body.get("image_base64", "")
            ext = "png" if str(body.get("format", "png")).lower() == "png" else "jpg"
            if not GENERATION_ID.fullmatch(jid) or not img_b64:
                self._send_json(400, {"ok": False, "error": "missing job_id or image_base64"})
                return
            try:
                raw = base64.b64decode(img_b64)
            except Exception as e:
                self._send_json(400, {"ok": False, "error": f"bad base64: {e}"})
                return
            fname = f"{jid}.{ext}"
            with LOCK:
                j = JOBS.get(jid)
                if j and j.get("worker_id") == wid and j.get("status") == "done":
                    self._send_json(200, {"ok": True, "image_url": j.get("image_url")})
                    return
                if j and j.get("worker_id") == wid and (
                    j.get("status") == "running" or
                    (j.get("error") == "broker restarted" and time.time() - j["created_at"] < 900)
                ):
                    (OUT_DIR / fname).write_bytes(raw)
                    j["status"] = "done"
                    j.pop("error", None)
                    j["progress"] = 100
                    j["progress_text"] = "生成完成"
                    j["image_url"] = f"/moss/outputs/{fname}"
                    j["finished_at"] = time.time()
                    j["elapsed_s"] = round(float(body.get("elapsed_s", j["finished_at"] - j.get("started_at", j["created_at"]))), 2)
                    if body.get("seed") is not None:
                        j["seed"] = int(body["seed"])
                    save_state()
                    GALLERY.import_generated([j])
                else:
                    self._send_json(409, {"ok": False, "error": "job is no longer assigned to this worker"})
                    return
                if wid in WORKERS:
                    WORKERS[wid]["state"] = "idle"
                    WORKERS[wid]["jobs_done"] = WORKERS[wid].get("jobs_done", 0) + 1
                    WORKERS[wid]["last_seen"] = time.time()
                LOCK.notify_all()
            self._send_json(200, {"ok": True, "image_url": f"/moss/outputs/{fname}"})
            return

        if path in ("/worker/fail", "/api/moss/worker/fail"):
            if not self._check_worker():
                return
            body = self._read_json(64 * 1024) or {}
            jid = str(body.get("job_id", ""))
            wid = str(body.get("worker_id", ""))
            err = str(body.get("error", "unknown worker error"))[:400]
            with LOCK:
                j = JOBS.get(jid)
                if j and j.get("worker_id") == wid and j.get("status") == "running":
                    j["status"] = "error"
                    j["error"] = err
                    j["progress_text"] = "生成失败"
                    j["finished_at"] = time.time()
                    save_state()
                if wid in WORKERS:
                    WORKERS[wid]["state"] = "idle"
                    WORKERS[wid]["last_seen"] = time.time()
                LOCK.notify_all()
            self._send_json(200, {"ok": True})
            return

        self._send_json(404, {"ok": False, "error": "not found"})


if __name__ == "__main__":
    load_state()
    GALLERY.import_generated(JOBS.values())
    srv = ThreadingHTTPServer((HOST, PORT), Handler)
    print(f"lain42-moss-broker listening on http://{HOST}:{PORT}", flush=True)
    srv.serve_forever()
