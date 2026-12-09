import unittest

from pager import page, page_count


class PagerTest(unittest.TestCase):
    def test_count_rounds_up(self):
        self.assertEqual(page_count(list(range(10)), 3), 4)
        self.assertEqual(page_count(list(range(9)), 3), 3)
        self.assertEqual(page_count([], 3), 0)

    def test_pages_hold_size_items(self):
        items = list(range(10))
        self.assertEqual(page(items, 0, 3), [0, 1, 2])
        self.assertEqual(page(items, 3, 3), [9])
        self.assertEqual(page(items, 4, 3), [])

    def test_size_must_be_positive(self):
        with self.assertRaises(ValueError):
            page_count([1], 0)


if __name__ == "__main__":
    unittest.main()
