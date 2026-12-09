"""Split a list into pages."""


def page_count(items, size):
    """How many pages of `size` items it takes to show every item."""
    if size < 1:
        raise ValueError("size must be at least 1")
    return (len(items) + size - 1) // size


def page(items, number, size):
    """The items on page `number`, counting from 0. An empty list past the last page."""
    if size < 1:
        raise ValueError("size must be at least 1")
    start = number * size
    return items[start:start + size]
