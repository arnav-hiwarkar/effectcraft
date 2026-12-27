import unittest

from gdeflate_cache import model, paired_loads, summarize


class CacheTests(unittest.TestCase):
    def test_io_bound_cannot_double_even_with_free_gpu_decode(self):
        result = model(1000, 1000, 10, storage=1)
        self.assertIsNone(result["model_required_gpu_GBs"])
        self.assertLess(result["model_load_ratio"], 2)

    def test_order_bias_and_write_amortization(self):
        rows = [(30, 10), (19, 10)] * 3 + [(30, 10)]
        self.assertEqual(summarize(rows, 0)["verdict"], "kill-load")
        report = summarize([(20, 10)] * 6, 30)
        self.assertEqual(report["hits_to_profit"], 4)
        self.assertEqual(report["verdict"], "hold-render-unmeasured")
        self.assertIsNone(summarize([(10, 20)] * 6, 0)["hits_to_profit"])

    def test_no_op_cannot_reuse_baseline_pixels(self):
        target = bytearray()
        def write():
            target[:] = b"rgba"

        with self.assertRaisesRegex(ValueError, "arm 0"):
            paired_loads(b"rgba", (lambda: None, write), target.clear, lambda: bytes(target), 5)

    def test_warmup_excluded_and_load_order_reversed(self):
        seen = []
        arms = (lambda: seen.append(0), lambda: seen.append(1))
        pairs = paired_loads(b"x", arms, lambda: None, lambda: b"x", 2)
        self.assertEqual(len(pairs), 2)
        self.assertEqual(seen[-4:], [0, 1, 1, 0])
