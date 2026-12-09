import unittest

from textkit import slugify


class SlugifyTest(unittest.TestCase):
    def test_words_are_lowercased_and_joined_by_hyphens(self):
        self.assertEqual(slugify("Hello, World!"), "hello-world")
        self.assertEqual(slugify("  Many   spaces here "), "many-spaces-here")

    def test_runs_of_other_characters_become_one_hyphen(self):
        self.assertEqual(slugify("a -- b __ c"), "a-b-c")
        self.assertEqual(slugify("--edge--"), "edge")

    def test_accents_are_dropped_and_other_letters_removed(self):
        self.assertEqual(slugify("Café Déjà Vu"), "cafe-deja-vu")
        self.assertEqual(slugify("naïve 東京 test"), "naive-test")

    def test_digits_stay(self):
        self.assertEqual(slugify("Version 2.0 Release"), "version-2-0-release")

    def test_max_length_cuts_at_a_hyphen(self):
        self.assertEqual(slugify("one two three four", max_length=12), "one-two")
        self.assertEqual(slugify("abcdefghij", max_length=4), "abcd")

    def test_nothing_left_is_an_empty_string(self):
        self.assertEqual(slugify("!!!"), "")


if __name__ == "__main__":
    unittest.main()
