"""Every item of a list route, following `next` to the last page."""

from typing import Any, Callable, Dict, List, Optional


def all_pages(fetch: Callable[..., Dict[str, Any]], **params: Any) -> List[Any]:
    """The `items` of every page `fetch(**params, cursor=...)` answers, until `next` is null.

    `fetch` is a list route, e.g. `client.json.apps.list`; `params` are its other arguments.
    """
    items: List[Any] = []
    cursor: Optional[str] = None
    while True:
        page = fetch(**params, **({} if cursor is None else {"cursor": cursor}))
        items.extend(page["items"])
        cursor = page["next"]
        if cursor is None:
            return items
