"""Real local core and a fake workstation. No access to the user's controller."""

import json
import os
import tempfile
import unittest
from pathlib import Path
from urllib.parse import urlsplit

from live import request, sandbox


class FakeStation:
    port = 0
    before = (True,)

    def tun(self):
        return self.before[0]

    def set_tun(self, value):
        self.before = (value,)


class Isolation(unittest.TestCase):
    def test_routing_and_emergency_restore(self):
        exe = Path(os.environ["CNODES_TEST_MIHOMO"])
        db = Path(os.environ["CNODES_TEST_COUNTRY_MMDB"])
        with tempfile.TemporaryDirectory() as tmp:
            trial = Path(tmp)
            cfg = {"clash": {}}
            fake = FakeStation()
            journal = trial / "tun-recovery.json"
            with sandbox(trial, cfg, fake, exe, db) as (router, proc):
                port = urlsplit(cfg["clash"]["controller"]).port
                token = cfg["clash"]["secret"]
                self.assertEqual(request(port, "wrong", "GET", "/configs")[0], 401)
                router.maintenance = True
                router.sequence = [False, True]
                off = b'{"tun":{"enable":false}}'
                self.assertEqual(request(port, token, "PATCH", "/configs", off)[0], 403)
                journal.touch()
                self.assertEqual(
                    request(port, token, "PUT", "/configs?force=true", b"{}")[0], 403
                )
                self.assertEqual(
                    request(port, token, "PATCH", "/configs", b'{"mode":"global"}')[0],
                    403,
                )
                self.assertEqual(request(port, token, "PATCH", "/configs", off)[0], 204)
                self.assertFalse(fake.tun())
                self.assertEqual(
                    request(
                        port, token, "PATCH", "/configs", b'{"tun":{"enable":true}}'
                    )[0],
                    204,
                )
                journal.unlink()
                self.assertFalse(
                    json.loads(request(port, token, "GET", "/configs")[1])["tun"][
                        "enable"
                    ]
                )
                self.assertTrue(fake.tun())
                router.publishing = False
                router.sequence = [False, True]
                journal.touch()
                self.assertEqual(request(port, token, "PATCH", "/configs", off)[0], 204)
            self.assertTrue(fake.tun())
            self.assertIsNotNone(proc.poll())

    def test_emergency_restore_without_journal(self):
        exe = Path(os.environ["CNODES_TEST_MIHOMO"])
        db = Path(os.environ["CNODES_TEST_COUNTRY_MMDB"])
        with tempfile.TemporaryDirectory() as tmp:
            trial = Path(tmp)
            cfg = {"clash": {}}
            fake = FakeStation()
            journal = trial / "tun-recovery.json"
            with sandbox(trial, cfg, fake, exe, db) as (router, proc):
                port = urlsplit(cfg["clash"]["controller"]).port
                token = cfg["clash"]["secret"]
                router.publishing = False
                router.sequence = [False]
                journal.touch()
                self.assertEqual(
                    request(
                        port, token, "PATCH", "/configs", b'{"tun":{"enable":false}}'
                    )[0],
                    204,
                )
                journal.unlink()
                self.assertFalse(fake.tun())
            self.assertTrue(fake.tun())
            self.assertIsNotNone(proc.poll())


if __name__ == "__main__":
    unittest.main()
