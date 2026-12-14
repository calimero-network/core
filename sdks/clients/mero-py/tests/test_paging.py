from calimero_client_py.paging import all_pages


def test_every_page_is_read_to_the_one_without_a_next():
    pages = {None: {"items": [1, 2], "next": "b"}, "b": {"items": [3], "next": None}}
    seen = []

    def fetch(cursor=None, **params):
        seen.append((cursor, params))
        return pages[cursor]

    assert all_pages(fetch, package="p") == [1, 2, 3]
    assert seen == [(None, {"package": "p"}), ("b", {"package": "p"})]
