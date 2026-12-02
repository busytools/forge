from python_sample import parse_items


def test_parse_items():
    assert parse_items("a,b") == ["a", "b"]
