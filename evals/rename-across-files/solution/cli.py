"""Prints the value of a stock file: one `name,quantity,unit_price_in_cents` per line."""

import sys

import inventory


def read(path):
    items = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.strip():
                name, quantity, price = line.strip().split(",")
                items.append((name, int(quantity), int(price)))
    return items


def main(argv):
    items = read(argv[1])
    print(inventory.total_price(items))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
