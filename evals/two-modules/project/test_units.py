import unittest

from units import convert, parse


class UnitsTest(unittest.TestCase):
    def test_convert(self):
        self.assertAlmostEqual(convert(1, "km", "m"), 1000.0)
        self.assertAlmostEqual(convert(12, "in", "ft"), 1.0)
        self.assertAlmostEqual(convert(1, "mi", "km"), 1.609344)
        self.assertAlmostEqual(convert(5, "m", "m"), 5.0)

    def test_unknown_units_are_refused(self):
        with self.assertRaises(ValueError):
            convert(1, "furlong", "m")
        with self.assertRaises(ValueError):
            convert(1, "m", "parsec")

    def test_parse(self):
        self.assertEqual(parse("12.5 km"), (12.5, "km"))
        self.assertEqual(parse("3ft"), (3.0, "ft"))
        self.assertEqual(parse("  -2 cm "), (-2.0, "cm"))

    def test_parse_refuses_bad_text(self):
        for bad in ["", "km", "12", "12 lightyears", "1.2.3 m"]:
            with self.assertRaises(ValueError, msg=bad):
                parse(bad)


if __name__ == "__main__":
    unittest.main()
