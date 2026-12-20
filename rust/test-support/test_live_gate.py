import unittest

from freeze_exits import select_historical
from live_gate import (EXIT_DIGEST, LEGACY_EXIT_DIGEST, identity, exit_retention,
                       pinned_exit_digest, quality, repeatability, results, within_deadline)


class GateTests(unittest.TestCase):
    def test_rotation_uses_only_historical_failures_at_the_anchor(self):
        nodes = [dict(server="sample.example", port=i, _exit="US", _best=77)
                 for i in range(1, 25)]
        history = [[dict(n, _exit=None) for n in nodes[1:]]]
        anchor = nodes[:-1]
        sample = select_historical(anchor, history)
        self.assertEqual(sample, select_historical(anchor[::-1], history))
        self.assertEqual(len(sample), 21)
        self.assertTrue(all(1 < n["port"] < 24 and set(n) == {"server", "port"}
                            for n in sample))
        with self.assertRaises(ValueError):
            select_historical(nodes[1:21] * 2, history)

    def test_exit_pin_is_versioned_and_never_self_approved(self):
        self.assertEqual(pinned_exit_digest({}), LEGACY_EXIT_DIGEST)
        self.assertNotEqual(EXIT_DIGEST, LEGACY_EXIT_DIGEST)
        self.assertEqual(pinned_exit_digest({"exit_fixture_sha256": EXIT_DIGEST}), EXIT_DIGEST)
        for invalid in [None, "", "0" * 64]:
            with self.assertRaises(ValueError):
                pinned_exit_digest({"exit_fixture_sha256": invalid})

    def test_extra_success_does_not_offset_lost_node(self):
        a = {1: "DE", 2: "US"}
        b = {1: "DE", 3: "US", 4: "JP"}
        gates = quality([a, b, b, a])
        self.assertTrue(gates["no_count_loss"])
        self.assertFalse(gates["stable_nodes_retained"])

    def test_disappearing_region(self):
        a = {1: "DE", 2: "US"}
        b = {1: "DE", 2: "DE"}
        self.assertFalse(quality([a, b, b, a])["stable_regions_retained"])

    def test_lost_count(self):
        a = {1: "DE", 2: "US"}
        self.assertFalse(quality([a, a, {1: "DE"}, a])["no_count_loss"])
        self.assertTrue(all(quality([a, a, a, a]).values()))

    def test_exit_count_can_hide_stable_node_loss(self):
        a = {1, 2}
        result = exit_retention([a, {1, 3}, {1, 4}, a], "sample")
        self.assertEqual(result["stable"], 2)
        self.assertEqual(result["retained"], 1)

    def test_union_hides_instability(self):
        stable = {i: "US" for i in range(20)}
        all_nodes = {i: "US" for i in range(30)}
        samples = [stable, {i: "US" for i in range(10)}, all_nodes, stable]
        self.assertTrue(all(quality(samples).values()))
        self.assertEqual(repeatability(samples, 30)["candidate_rates"], [0.5, 1.0])
        a = {1: "US", 2: "DE"}
        samples = [a, {1: "US"}, {2: "DE"}, a]
        self.assertEqual(exit_retention(list(map(set, samples)), "fixture")["retained"], 2)
        info = repeatability(samples, 2)
        self.assertEqual(info["both_rate"], 0)
        self.assertTrue(info["small_sample"])
        self.assertEqual(info["missing_regions"], [["DE"], ["US"]])
        self.assertIsNone(repeatability([{}] * 4, 0)["both_rate"])

    def test_region_changes_cover_candidate_only_and_baseline(self):
        a1 = {1: "US", 2: "DE"}
        a2 = {1: "US", 2: "DE"}
        # 节点 3 不在基线稳定集内，但在候选两轮均出现且地区跳变；
        # 节点 1 在 B1 相对基线发生变化，节点 2 在 B2 相对基线发生变化。
        b1 = {1: "JP", 2: "DE", 3: "SG"}
        b2 = {1: "US", 2: "FR", 3: "HK"}
        info = repeatability([a1, b1, b2, a2], 3)
        self.assertEqual(info["changed_region_between_candidates"], 3)
        self.assertEqual(info["changed_region_from_baseline"], [1, 1])

    def test_strict_deadline(self):
        self.assertTrue(within_deadline(419.999, 419900))
        self.assertFalse(within_deadline(420, 419950))
        self.assertFalse(within_deadline(419.9, 420000))
        with self.assertRaises(ValueError):
            within_deadline(317, 400000)

    def test_bad_status_cannot_pass(self):
        with self.assertRaises(ValueError):
            results([{"_https_ok": True, "_https": {"google": [204], "cf": [200]}}])

    def test_connection_identity_matches_runtime(self):
        a = dict(type="vless", server="Host.Example", port="443", uuid="ABC",
                 network="tcp", name="first", _best=123)
        b = dict(type="vless", server="host.example", port=443, uuid="abc")
        self.assertEqual(identity(a), identity(b))
        self.assertNotEqual(identity(a), identity(dict(b, uuid="different")))

    def test_empty_data_cannot_pass(self):
        self.assertFalse(all(quality([{}, {}, {}, {}]).values()))


if __name__ == "__main__":
    unittest.main()
