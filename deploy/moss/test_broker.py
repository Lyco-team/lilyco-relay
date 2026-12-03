import base64
import io
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

from PIL import Image


class BrokerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        folder = Path(self.temp.name)
        self.admin = "a" * 64
        self.worker = "fixture-worker"
        (folder / "worker.token").write_text(self.worker)
        (folder / "gallery-admin.key").write_text(self.admin)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        self.base = f"http://127.0.0.1:{port}"
        self.env = {**os.environ, "MOSS_HOST": "127.0.0.1", "MOSS_PORT": str(port),
                    "MOSS_DATA_DIR": str(folder), "MOSS_OUT_DIR": str(folder / "outputs")}
        self.addCleanup(self.stop)
        self.process = None
        self.start()

    def start(self):
        self.process = subprocess.Popen([sys.executable, str(Path(__file__).with_name("broker.py"))],
                                        env=self.env, stdout=subprocess.DEVNULL)
        for _ in range(50):
            try:
                self.request("/status")
                return
            except urllib.error.URLError:
                time.sleep(0.02)
        self.fail("Broker failed to start")

    def stop(self):
        if self.process is not None:
            self.process.terminate()
            self.process.wait(timeout=5)
            self.process = None

    def request(self, path, method="GET", data=None, key=None):
        headers = {"Content-Type": "application/json"}
        if key:
            headers["Authorization"] = f"Bearer {key}"
        body = json.dumps(data).encode() if data is not None else None
        with urllib.request.urlopen(urllib.request.Request(self.base + path, data=body,
                                                           headers=headers, method=method), timeout=3) as response:
            return json.load(response)

    @staticmethod
    def image():
        output = io.BytesIO()
        Image.new("RGB", (16, 12), (20, 90, 160)).save(output, format="PNG")
        return base64.b64encode(output.getvalue()).decode()

    def test_gallery_auth_and_crud_survive_restart(self):
        path = "/api/moss/admin/gallery"
        for method, uri in (("GET", path), ("POST", path), ("PATCH", path + "/missing"),
                            ("DELETE", path + "/missing")):
            with self.assertRaises(urllib.error.HTTPError) as denied:
                self.request(uri, method)
            self.assertEqual(401, denied.exception.code)

        item = self.request(path, "POST", {"title": "初稿", "image_base64": self.image()}, self.admin)["item"]
        jid = item["id"]
        self.assertEqual(16, item["width"])
        self.request(path + "/" + jid, "PATCH", {"title": "封面", "description": "已审"}, self.admin)
        result = self.request(path + "?" + urllib.parse.urlencode({"q": "封面"}), key=self.admin)
        self.assertEqual(jid, result["items"][0]["id"])
        self.request(path + "/" + jid, "DELETE", key=self.admin)
        self.assertEqual([], self.request("/gallery")["items"])
        self.stop()
        self.start()
        hidden = self.request(path, key=self.admin)["items"][0]
        self.assertTrue(hidden["hidden"])
        self.assertEqual("封面", hidden["title"])
        self.request(path + "/" + jid, "PATCH", {"hidden": False}, self.admin)
        self.assertEqual(jid, self.request("/gallery")["items"][0]["id"])

    def test_running_job_reconnects_after_broker_restart(self):
        first = self.request("/jobs", "POST", {"prompt": "Fixture one"})["job"]["id"]
        queued = self.request("/jobs", "POST", {"prompt": "Fixture two"})["job"]["id"]
        claim = self.request("/worker/claim", "POST", {"worker_id": "test-gpu", "wait_s": 1}, self.worker)
        self.assertEqual(first, claim["job"]["id"])
        self.stop()
        self.start()
        self.assertEqual("running", self.request("/jobs/" + first)["job"]["status"])
        self.assertEqual("queued", self.request("/jobs/" + queued)["job"]["status"])
        self.request("/worker/complete", "POST", {"job_id": first, "worker_id": "test-gpu",
                                                  "image_base64": self.image()}, self.worker)
        self.assertEqual(first, self.request("/gallery")["items"][0]["id"])
        self.assertIsNone(self.request("/jobs/" + first)["job"]["error"])


if __name__ == "__main__":
    unittest.main()
