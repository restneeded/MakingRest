"""Stock items and what they are worth."""


def total_price(items):
    """The value of `items`, a list of (name, quantity, unit_price) tuples, in cents."""
    return sum(quantity * unit_price for _, quantity, unit_price in items)


def most_valuable(items):
    """The name of the line worth the most, or None for no items."""
    if not items:
        return None
    return max(items, key=lambda item: total_price([item]))[0]
