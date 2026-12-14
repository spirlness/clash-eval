import unittest

from live_gate import identity, exit_retention, quality, results, within_deadline


class GateTests(unittest.TestCase):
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
