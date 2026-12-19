import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from live import BASELINE_HASH, detect_fallback, select_fixed_sample, verify_baseline


class LiveUnitTests(unittest.TestCase):
    def test_select_fixed_sample_caps_over_30_regions(self):
        results = [
            {
                "name": f"node-{i}",
                "type": "vless",
                "server": f"s{i}.example",
                "port": 443,
                "uuid": f"00000000-0000-4000-8000-{i:012d}",
                "_exit": f"R{i:02d}",
                "_https_ok": True,
                "_https": {"gstatic": [204, 10]},
            }
            for i in range(35)
        ]
        sample = select_fixed_sample(results)
        self.assertEqual(len(sample), 30)
        self.assertEqual(len({n["_exit"] for n in sample}), 30)
        self.assertTrue(all("_https" not in n and "_https_ok" not in n for n in sample))

    def test_select_fixed_sample_fills_when_under_30_regions(self):
        regions = ["US", "JP", "HK"]
        results = [
            {
                "name": f"node-{i}",
                "type": "vless",
                "server": f"s{i}.example",
                "port": 443,
                "_exit": regions[i % len(regions)],
                "_https_ok": True,
            }
            for i in range(40)
        ]
        sample = select_fixed_sample(results)
        self.assertEqual(len(sample), 30)
        self.assertEqual({n["_exit"] for n in sample}, set(regions))
        self.assertEqual(len({n["name"] for n in sample}), 30)

    def test_select_fixed_sample_rejects_fewer_than_30_nodes(self):
        results = [{"name": f"n{i}", "_exit": "US"} for i in range(29)]
        with self.assertRaises(ValueError):
            select_fixed_sample(results)

    def test_detect_fallback_uses_structured_metrics(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "scan-metrics.json").write_text(
                json.dumps({"switch_failures": 0, "init_failures": 0}),
                encoding="utf8",
            )
            self.assertFalse(detect_fallback("scan", folder, "文本含降级但不应误判"))

            (folder / "scan-metrics.json").write_text(
                json.dumps({"switch_failures": 1, "init_failures": 0}),
                encoding="utf8",
            )
            self.assertTrue(detect_fallback("scan", folder, ""))

            (folder / "verify-metrics.json").write_text(
                json.dumps({"switch_failures": 0, "init_failures": 1}),
                encoding="utf8",
            )
            self.assertTrue(detect_fallback("verify", folder, ""))

    def test_detect_fallback_maintain_and_legacy_baseline_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            live_dir = folder / "runs" / "live"
            live_dir.mkdir(parents=True)
            (live_dir / "scan-metrics.json").write_text(
                json.dumps({"switch_failures": 0, "init_failures": 0}),
                encoding="utf8",
            )
            (live_dir / "verify-metrics.json").write_text(
                json.dumps({"switch_failures": 0}),
                encoding="utf8",
            )
            self.assertFalse(detect_fallback("maintain", folder, "normal log"))
            self.assertTrue(
                detect_fallback("maintain", folder, "辅助内核切换失败，交由主内核重试")
            )

    def test_verify_baseline_default_and_explicit_hash(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "baseline.exe"
            content = b"fake-baseline-binary"
            binary.write_bytes(content)
            actual = hashlib.sha256(content).hexdigest()
            self.assertNotEqual(actual, BASELINE_HASH)

            with self.assertRaisesRegex(
                ValueError, "expected pinned dual-core baseline"
            ):
                verify_baseline(binary)

            self.assertEqual(verify_baseline(binary, actual), actual)
            self.assertEqual(verify_baseline(binary, f"  {actual.upper()}  "), actual)

            wrong = "0" * 64
            with self.assertRaisesRegex(
                ValueError, "expected pinned dual-core baseline"
            ):
                verify_baseline(binary, wrong)

            for invalid in ("", "not-a-sha256", "a" * 63, "g" * 64):
                with self.assertRaisesRegex(ValueError, "invalid baseline hash"):
                    verify_baseline(binary, invalid)


if __name__ == "__main__":
    unittest.main()
