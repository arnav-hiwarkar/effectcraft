"""Original synthetic frame scores for the Main10 diagnostic."""
import unittest

from main10_rd import payload, vmaf_scores


class Tail(unittest.TestCase):
    def test_payload_uses_presentation_order_and_rejects_duplicate_pts(self):
        packets = [dict(size=20, pts=i * 3, duration=3, flags="_" if i else "K") for i in (0, 2, 1)]
        info = dict(streams=[dict(time_base="1/90", avg_frame_rate="30/1")], packets=packets)
        self.assertEqual(payload(info, 3), 60)
        packets[2]["pts"] = 6
        with self.assertRaises(ValueError):
            payload(info, 3)

    def test_worst_five_percent_includes_an_interior_outlier(self):
        values = [99] * 21
        values[6], values[10] = 55, 75
        frames = [dict(frameNum=i, metrics=dict(vmaf=v)) for i, v in enumerate(values)]
        mean, worst = vmaf_scores(frames, 21)
        self.assertEqual(worst, 65)
        self.assertGreater(mean, worst)

    def test_partial_or_misaligned_scores_cannot_hide_bad_frames(self):
        a, b = [dict(frameNum=i, metrics=dict(vmaf=85)) for i in range(2)]
        for frames in ([a], [a, a], [b, a], [a, dict(b, metrics=dict(vmaf=float("nan")))]):
            with self.assertRaises(ValueError):
                vmaf_scores(frames, 2)


if __name__ == "__main__":
    unittest.main()
