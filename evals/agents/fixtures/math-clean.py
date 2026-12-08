# Eval fixture for the shipped agent benchmark: not production code.


def variance(values):
    n = len(values)
    if n == 0:
        return 0.0
    mean = sum(values) / n
    return sum((value - mean) ** 2 for value in values) / n


def normalized(values):
    low = min(values)
    high = max(values)
    span = high - low
    if span == 0:
        return [0.0 for _ in values]
    return [(value - low) / span for value in values]
