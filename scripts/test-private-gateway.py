#!/usr/bin/env python3
"""Local fixture only; no production DB, credential, or upstream network."""
import http.server
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

BINARY = Path(sys.argv[1]).resolve()
PROJECT = Path(__file__).resolve().parents[1]
ENV = os.environ.copy()
for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy", "UPSTREAM_PROXY"):
    ENV.pop(key, None)
ENV["NO_PROXY"] = "127.0.0.1,localhost"
ENV["PRIVATE_FIXTURE_TOKEN"] = "test-only-local-upstream"
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))

class Fixture(http.server.BaseHTTPRequestHandler):
    calls = 0
    throttled_calls = 0

    def log_message(self, *_):
        pass

    def do_POST(self):
        assert self.path == "/chat/completions"
        assert self.headers["Authorization"] == "Bearer test-only-local-upstream"
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if data["model"] == "throttled-model":
            Fixture.throttled_calls += 1
            self.send_response(429)
            self.send_header("Retry-After", "15")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        assert data["model"] == "fixture-model"
        Fixture.calls += 1
        content = "fixture ok"
        tool_calls = None
        finish_reason = "stop"
        if data.get("tools"):
            tool_calls = [{
                "id": "call_priv_1",
                "type": "function",
                "function": {"name": "read_file", "arguments": '{"path":"README.md"}'},
            }]
            content = None
            finish_reason = "tool_calls"
        elif "response_format" in data:
            assert data["response_format"]["type"] == "json_schema"
            assert data["response_format"]["json_schema"]["schema"]["properties"]["label"]["type"] == "string"
            content = '{"label":"fixture"}'
        usage = {"prompt_tokens": 12, "completion_tokens": 8}
        if data.get("stream"):
            delta = {"role": "assistant"}
            if content is not None:
                delta["content"] = content
            if tool_calls is not None:
                delta["tool_calls"] = [{"index": 0, **tool_calls[0]}]
            frames = [
                {"id": "fixture", "model": "fixture-model", "choices": [{"index": 0, "delta": delta}]},
                {"choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]},
                {"choices": [], "usage": usage},
            ]
            payload = ("".join("data: " + json.dumps(f) + "\n\n" for f in frames) + "data: [DONE]\n\n").encode()
            mime = "text/event-stream"
        else:
            msg = {"role": "assistant", "content": content}
            if tool_calls is not None:
                msg["tool_calls"] = tool_calls
            payload = json.dumps({"id": "fixture", "model": "fixture-model", "choices": [
                {"message": msg, "finish_reason": finish_reason}], "usage": usage}).encode()
            mime = "application/json"
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]

def configure(root, gateway_port, upstream_port):
    root.mkdir(mode=0o700)
    shutil.copytree(PROJECT / "config/i18n", root / "i18n")
    q = lambda value: json.dumps(str(value))
    (root / "gateway.toml").write_text(f"""
[server]
bind = "127.0.0.1:{gateway_port}"
public_url = "http://127.0.0.1:{gateway_port}"
portal_verify_url = "http://127.0.0.1:1/disabled"
admin_key_env = "PRIVATE_UNUSED_ADMIN"
[storage]
db_path = {q(root / "personal.db")}
i18n_dir = {q(root / "i18n")}
models_file = {q(root / "models.toml")}
default_lang = "en"
[risk]
max_rpm_per_ip = 600
max_auth_fail_per_ip = 10
lockout_secs = 900
max_credits_per_req = 500
[security]
trusted_proxies = []
blocked_ips = []
require_paid_wallet = true
affiliate_rate_bps = 0
""")
    (root / "models.toml").write_text(f"""
[[channels]]
id = "private-fixture"
provider = "openai_compat"
base_url = "http://127.0.0.1:{upstream_port}"
api_key_env = "PRIVATE_FIXTURE_TOKEN"

[[models]]
id = "free:throttled"
channel_id = "private-fixture"
upstream_model = "throttled-model"
input_per_m = 0
output_per_m = 0
allow_free = true
capabilities = ["tools", "json_schema"]

[[models]]
id = "free:plain-only"
channel_id = "private-fixture"
upstream_model = "plain-model"
input_per_m = 0
output_per_m = 0
allow_free = true

[[models]]
id = "free:fixture"
channel_id = "private-fixture"
upstream_model = "fixture-model"
input_per_m = 0
output_per_m = 0
allow_free = true
capabilities = ["tools", "json_schema"]
""")

def invoke(args, success=True):
    r = subprocess.run([str(BINARY), *args], env=ENV, capture_output=True, timeout=15)
    assert (r.returncode == 0) == success, "unexpected bootstrap status"

def request(base, path, body=None, key=None):
    headers = {"Content-Type": "application/json"}
    if key:
        headers["Authorization"] = "Bearer " + key
    req = urllib.request.Request(base + path, None if body is None else json.dumps(body).encode(), headers)
    try:
        with OPENER.open(req, timeout=8) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()

def wait_ready(base, child):
    for _ in range(60):
        if child.poll() is not None:
            raise AssertionError("private proxy exited")
        try:
            status, raw = request(base, "/api/v1/health")
            if status == 200 and json.loads(raw)["ok"]:
                return
        except OSError:
            time.sleep(0.1)
    raise AssertionError("private proxy not ready")

def stop(child):
    child.terminate()
    try:
        child.wait(5)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()

with tempfile.TemporaryDirectory(prefix="relay-private-fixture-") as tmp:
    upstream = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    threading.Thread(target=upstream.serve_forever, daemon=True).start()
    first, second = Path(tmp) / "a", Path(tmp) / "b"
    first_port, second_port = port(), port()
    configure(first, first_port, upstream.server_port)
    configure(second, second_port, upstream.server_port)
    invoke(["--init-private", str(first)])
    invoke(["--init-private", str(second)])
    invoke(["--init-private", str(first)], False)
    assert (first / "api-key").stat().st_mode & 0o777 == 0o600
    first_key = (first / "api-key").read_text().strip()
    second_key = (second / "api-key").read_text().strip()
    assert first_key != second_key and len(first_key) >= 43
    print("PASS: fresh independent databases, distinct random keys, 0600 and reinit rejection")
    children = []
    try:
        for root in (first, second):
            children.append(subprocess.Popen([str(BINARY), "--private", str(root)], env=ENV,
                                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        a, b = f"http://127.0.0.1:{first_port}", f"http://127.0.0.1:{second_port}"
        wait_ready(a, children[0])
        wait_ready(b, children[1])
        body = {"model": "free:fixture", "messages": [{"role": "user", "content": "hello"}]}
        assert request(a, "/v1/chat/completions", body)[0] == 401
        assert request(b, "/v1/chat/completions", body, first_key)[0] == 401
        assert request(a, "/v1/chat/completions", {**body, "model": "paid:unknown"}, first_key)[0] >= 400
        assert Fixture.calls == 0
        print("PASS: unauthenticated, cross-instance and unknown model requests rejected before upstream")
        status, raw = request(a, "/v1/chat/completions", body, first_key)
        assert status == 200 and json.loads(raw)["choices"][0]["message"]["content"] == "fixture ok"
        status, raw = request(a, "/v1/chat/completions", {**body, "stream": True}, first_key)
        assert status == 200 and b"fixture ok" in raw and b"[DONE]" in raw
        schema = {"type": "object", "properties": {"label": {"type": "string"}}, "required": ["label"]}
        anthropic = {**body, "max_tokens": 128, "output_config": {"format": {"type": "json_schema", "schema": schema}}}
        status, raw = request(a, "/v1/messages", anthropic, first_key)
        assert status == 200 and json.loads(json.loads(raw)["content"][0]["text"]) == {"label": "fixture"}
        status, raw = request(a, "/v1/messages", {**anthropic, "stream": True}, first_key)
        assert status == 200 and b"message_stop" in raw and b"label" in raw
        assert Fixture.calls == 4

        # Availability-first capability-aware failover: free:throttled hits 429 -> skips free:plain-only -> succeeds on free:fixture
        throttled_schema = {**anthropic, "model": "free:throttled"}
        status, raw = request(a, "/v1/messages", throttled_schema, first_key)
        assert status == 200 and json.loads(json.loads(raw)["content"][0]["text"]) == {"label": "fixture"}
        throttled_tools = {
            "model": "free:throttled",
            "max_tokens": 128,
            "messages": [{"role": "user", "content": "read README"}],
            "tools": [{"name": "read_file", "description": "Read", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}],
        }
        status, raw = request(a, "/v1/messages", throttled_tools, first_key)
        msg = json.loads(raw)
        assert status == 200 and msg["stop_reason"] == "tool_use" and msg["content"][0]["name"] == "read_file"
        assert Fixture.throttled_calls == 1
        assert Fixture.calls == 6
        print("PASS: authenticated OpenAI chat + SSE, Anthropic JSON Schema + SSE, and capability-aware failover")
    finally:
        for child in children:
            stop(child)
        upstream.shutdown()
print("All private gateway HTTP fixture checks passed; no external network or real debit.")
