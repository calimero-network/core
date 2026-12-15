"""Every item of a list route, following `next` to the last page."""

from typing import Any, Callable, Dict, List, Optional, Set


def all_pages(fetch: Callable[..., Dict[str, Any]], **params: Any) -> List[Any]:
    """The `items` of every page `fetch(**params, cursor=...)` answers, until `next` is null.

    `fetch` is a list route, e.g. `client.json.apps.list`; `params` are its other arguments.
    A cursor the node repeats raises `RuntimeError`.
    """
    items: List[Any] = []
    seen: Set[str] = set()
    cursor: Optional[str] = None
    while True:
        page = fetch(**params, **({} if cursor is None else {"cursor": cursor}))
        items.extend(page["items"])
        cursor = page["next"]
        if cursor is None:
            return items
        if cursor in seen:
            raise RuntimeError(
                f"the node repeated cursor {cursor} (a node of an older release ignores cursor)"
            )
        seen.add(cursor)
