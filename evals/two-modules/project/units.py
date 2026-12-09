"""Length conversions between metric and imperial units."""

# Metres in one of each unit.
METRES = {
    "mm": 0.001,
    "cm": 0.01,
    "m": 1.0,
    "km": 1000.0,
    "in": 0.0254,
    "ft": 0.3048,
    "yd": 0.9144,
    "mi": 1609.344,
}


def convert(value, source, target):
    """`value` in unit `source`, expressed in unit `target`. Unknown units raise ValueError."""
    raise NotImplementedError


def parse(text):
    """A length such as "12.5 km" or "3ft" as (value, unit). Bad text raises ValueError."""
    raise NotImplementedError
