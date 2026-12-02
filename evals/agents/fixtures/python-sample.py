def parse_items(text):
    if text is None:
        return None
    return [item.strip() for item in text.split(",") if item.strip()]


def save(document):
    data = document.get("data")
    try:
        write(data)
    except OSError:
        pass


def write(data):
    if data is None:
        raise ValueError("no data")
    return data
