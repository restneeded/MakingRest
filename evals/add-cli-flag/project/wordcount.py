"""Counts the lines, words, and characters of a text file."""

import argparse
import sys


def counts(text):
    return len(text.splitlines()), len(text.split()), len(text)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path")
    args = parser.parse_args(argv)
    with open(args.path, encoding="utf-8") as f:
        text = f.read()
    lines, words, chars = counts(text)
    print(f"{lines} {words} {chars}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
