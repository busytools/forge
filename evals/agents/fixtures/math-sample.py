# Eval fixture for the shipped agent benchmark: not production code.


def variance(values):
    n = len(values)
    mean = sum(values) / n
    return sum(x * x for x in values) / n - mean * mean


def normalized(values):
    low = min(values)
    high = max(values)
    return [(value - low) / (high - low) for value in values]
