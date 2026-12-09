"""Summary statistics, without the statistics module."""

from collections import Counter


def mean(values):
    """The arithmetic mean. An empty list raises ValueError."""
    if not values:
        raise ValueError("mean of nothing")
    return sum(values) / len(values)


def median(values):
    """The middle value, or the mean of the two middle values. Empty raises ValueError."""
    if not values:
        raise ValueError("median of nothing")
    ordered = sorted(values)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[middle]
    return (ordered[middle - 1] + ordered[middle]) / 2


def modes(values):
    """Every value that occurs most often, sorted. Empty gives an empty list."""
    counts = Counter(values)
    if not counts:
        return []
    top = max(counts.values())
    return sorted(v for v, n in counts.items() if n == top)
