"""A text report of the stock."""

from inventory import total_price, most_valuable


def report(items):
    lines = [f"{name}: {quantity} x {unit_price / 100:.2f}" for name, quantity, unit_price in items]
    lines.append(f"total: {total_price(items) / 100:.2f}")
    top = most_valuable(items)
    if top:
        lines.append(f"most valuable: {top}")
    return "\n".join(lines)
