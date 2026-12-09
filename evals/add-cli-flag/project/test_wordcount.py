import pathlib
import subprocess
import sys
import tempfile
import unittest

TEXT = "the cat and the hat\nThe bat and a cat.\n"


def run(*args):
    with tempfile.TemporaryDirectory() as folder:
        path = pathlib.Path(folder, "sample.txt")
        path.write_text(TEXT, encoding="utf-8")
        done = subprocess.run(
            [sys.executable, "wordcount.py", str(path), *args],
            capture_output=True,
            text=True,
            cwd=pathlib.Path(__file__).parent,
        )
    return done.returncode, done.stdout.strip()


class WordCountTest(unittest.TestCase):
    def test_totals_still_work(self):
        self.assertEqual(run(), (0, "2 10 39"))

    def test_top_words_ignore_case_and_punctuation(self):
        code, out = run("--top", "3")
        self.assertEqual(code, 0)
        self.assertEqual(out.splitlines(), ["the 3", "and 2", "cat 2"])

    def test_top_more_than_there_are(self):
        code, out = run("--top", "50")
        self.assertEqual(code, 0)
        self.assertEqual(len(out.splitlines()), 6)

    def test_top_must_be_a_positive_number(self):
        self.assertNotEqual(run("--top", "zero")[0], 0)
        self.assertNotEqual(run("--top", "0")[0], 0)


if __name__ == "__main__":
    unittest.main()
