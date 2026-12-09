"""A text report of the stock."""

from inventory import calc_total, most_valuable


def report(items):
    lines = [f"{name}: {quantity} x {unit_price / 100:.2f}" for name, quantity, unit_price in items]
    lines.append(f"total: {calc_total(items) / 100:.2f}")
    top = most_valuable(items)
    if top:
        lines.append(f"most valuable: {top}")
    return "\n".join(lines)
