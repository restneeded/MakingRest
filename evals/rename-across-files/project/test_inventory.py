import io
import pathlib
import tempfile
import unittest
from contextlib import redirect_stdout

ITEMS = [("bolt", 10, 25), ("nut", 100, 5), ("gear", 2, 450)]


class InventoryTest(unittest.TestCase):
    def test_total_price(self):
        from inventory import total_price

        self.assertEqual(total_price(ITEMS), 1650)
        self.assertEqual(total_price([]), 0)

    def test_most_valuable(self):
        from inventory import most_valuable

        self.assertEqual(most_valuable(ITEMS), "gear")

    def test_report(self):
        from report import report

        text = report(ITEMS)
        self.assertIn("total: 16.50", text)
        self.assertIn("most valuable: gear", text)

    def test_cli(self):
        import cli

        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "stock.csv")
            path.write_text("bolt,10,25\nnut,100,5\n", encoding="utf-8")
            out = io.StringIO()
            with redirect_stdout(out):
                self.assertEqual(cli.main(["cli", str(path)]), 0)
        self.assertEqual(out.getvalue().strip(), "750")

    def test_the_old_name_is_gone(self):
        here = pathlib.Path(__file__).parent
        for source in here.glob("*.py"):
            if source.name.startswith("test_"):
                continue
            self.assertNotIn("calc_total", source.read_text(encoding="utf-8"), source.name)


if __name__ == "__main__":
    unittest.main()
