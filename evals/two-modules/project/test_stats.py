import sys
import unittest

from stats import mean, median, modes


class StatsTest(unittest.TestCase):
    def test_mean(self):
        self.assertAlmostEqual(mean([1, 2, 3, 4]), 2.5)
        with self.assertRaises(ValueError):
            mean([])

    def test_median(self):
        self.assertEqual(median([3, 1, 2]), 2)
        self.assertAlmostEqual(median([4, 1, 3, 2]), 2.5)
        with self.assertRaises(ValueError):
            median([])

    def test_median_leaves_the_input_alone(self):
        values = [3, 1, 2]
        median(values)
        self.assertEqual(values, [3, 1, 2])

    def test_modes(self):
        self.assertEqual(modes([1, 2, 2, 3, 3]), [2, 3])
        self.assertEqual(modes([5]), [5])
        self.assertEqual(modes([]), [])

    def test_no_statistics_module(self):
        sys.modules.pop("statistics", None)
        import importlib
        import stats

        importlib.reload(stats)
        self.assertNotIn("statistics", sys.modules)


if __name__ == "__main__":
    unittest.main()
