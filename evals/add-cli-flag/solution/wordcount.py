"""Counts the lines, words, and characters of a text file."""

import argparse
import re
import sys
from collections import Counter


def counts(text):
    return len(text.splitlines()), len(text.split()), len(text)


def positive(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("must be at least 1")
    return number


def top_words(text, n):
    words = Counter(re.findall(r"[a-z']+", text.lower()))
    return sorted(words.items(), key=lambda item: (-item[1], item[0]))[:n]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path")
    parser.add_argument("--top", type=positive, metavar="N")
    args = parser.parse_args(argv)
    with open(args.path, encoding="utf-8") as f:
        text = f.read()
    if args.top:
        for word, count in top_words(text, args.top):
            print(f"{word} {count}")
        return 0
    lines, words, chars = counts(text)
    print(f"{lines} {words} {chars}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
