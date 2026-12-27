import unittest

from font_search import summary


class FontSearchTests(unittest.TestCase):
    def test_a_slow_pair_is_not_hidden_by_the_medians(self):
        walls = [("before", 0, 4.0), ("after", 0, 2.0), ("after", 1, 2.0), ("before", 1, 4.0), ("before", 2, 1.0), ("after", 2, 2.0)]
        s = summary([dict(arm=arm, trial=trial, process_s=wall) for arm, trial, wall in walls])
        self.assertEqual((s["pairs"], s["cut"], s["worst"]), (3, 0.5, -1.0))


if __name__ == "__main__":
    unittest.main()
