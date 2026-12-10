from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...types import File, FileTypes
from ...types import UNSET, Unset
from io import BytesIO
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    method: str,
    *,
    args: Union[Unset, str] = UNSET,
    min_index: Union[Unset, int] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["args"] = args

    params["minIndex"] = min_index

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/public/{method}".format(
            app=app,
            method=method,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, File]]:
    if response.status_code == 200:
        response_200 = File(payload=BytesIO(response.content))

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 404:
        response_404 = Error.from_dict(response.json())

        return response_404

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, File]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    method: str,
    *,
    client: Union[AuthenticatedClient, Client],
    args: Union[Unset, str] = UNSET,
    min_index: Union[Unset, int] = UNSET,
) -> Response[Union[Error, File]]:
    r"""Read a public view

     A view the app's release marks `public_view`, run as an anonymous visitor with no credentials: a
    value answers as JSON (at most 64 KiB, `413 TOO_LARGE`), a stream as its bytes with the first file's
    content type (`application/octet-stream` for none). Egress: the release declares `bytes.egress` and
    the owner has \"Allow public file links\" on, else `404` with no hint whether the method exists, as
    for a method not marked `public_view`. `args` is the view's arguments as URL-encoded JSON (at most
    16 KiB of query; `400 BAD_QUERY`), `minIndex` an entry the view waits for (`503 NOT_CAUGHT_UP`).
    Also served in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-
    Origin: *`), so a browser's `<img>` reads it; every answer carries `Content-Security-Policy:
    sandbox; default-src 'none'` and `X-Content-Type-Options: nosniff`, and a success is cached at most
    60 s. A stream is logged in the egress log as `public` and is cut when the owner turns egress off. A
    read that reaches a marked method of an app this node holds open takes from 600 a minute per app on
    each node and 6,000 per node (`429 TOO_MANY_READS`); each default read is served through the app's
    leader, which carries the sum over nodes. A value is not logged or counted, so with the switch on up
    to about 37.5 MiB a minute per app per node (600 values of 64 KiB) leave unlogged; streams are
    logged. The operator rate-limits per client at the TLS front. A `HEAD` of a stream sends its headers
    only: no body, no stream slot, no log row. Anything short of a declaring app, a marked method and
    the switch on (as this node holds it) is the same `404`, before `args` is read and before a read
    token is taken. Any other method is `405`; `Range` is not supported.

    **Who:** anyone.

    Args:
        app (str):
        method (str):
        args (Union[Unset, str]):
        min_index (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
        method=method,
        args=args,
        min_index=min_index,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    method: str,
    *,
    client: Union[AuthenticatedClient, Client],
    args: Union[Unset, str] = UNSET,
    min_index: Union[Unset, int] = UNSET,
) -> Optional[Union[Error, File]]:
    r"""Read a public view

     A view the app's release marks `public_view`, run as an anonymous visitor with no credentials: a
    value answers as JSON (at most 64 KiB, `413 TOO_LARGE`), a stream as its bytes with the first file's
    content type (`application/octet-stream` for none). Egress: the release declares `bytes.egress` and
    the owner has \"Allow public file links\" on, else `404` with no hint whether the method exists, as
    for a method not marked `public_view`. `args` is the view's arguments as URL-encoded JSON (at most
    16 KiB of query; `400 BAD_QUERY`), `minIndex` an entry the view waits for (`503 NOT_CAUGHT_UP`).
    Also served in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-
    Origin: *`), so a browser's `<img>` reads it; every answer carries `Content-Security-Policy:
    sandbox; default-src 'none'` and `X-Content-Type-Options: nosniff`, and a success is cached at most
    60 s. A stream is logged in the egress log as `public` and is cut when the owner turns egress off. A
    read that reaches a marked method of an app this node holds open takes from 600 a minute per app on
    each node and 6,000 per node (`429 TOO_MANY_READS`); each default read is served through the app's
    leader, which carries the sum over nodes. A value is not logged or counted, so with the switch on up
    to about 37.5 MiB a minute per app per node (600 values of 64 KiB) leave unlogged; streams are
    logged. The operator rate-limits per client at the TLS front. A `HEAD` of a stream sends its headers
    only: no body, no stream slot, no log row. Anything short of a declaring app, a marked method and
    the switch on (as this node holds it) is the same `404`, before `args` is read and before a read
    token is taken. Any other method is `405`; `Range` is not supported.

    **Who:** anyone.

    Args:
        app (str):
        method (str):
        args (Union[Unset, str]):
        min_index (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return sync_detailed(
        app=app,
        method=method,
        client=client,
        args=args,
        min_index=min_index,
    ).parsed


async def asyncio_detailed(
    app: str,
    method: str,
    *,
    client: Union[AuthenticatedClient, Client],
    args: Union[Unset, str] = UNSET,
    min_index: Union[Unset, int] = UNSET,
) -> Response[Union[Error, File]]:
    r"""Read a public view

     A view the app's release marks `public_view`, run as an anonymous visitor with no credentials: a
    value answers as JSON (at most 64 KiB, `413 TOO_LARGE`), a stream as its bytes with the first file's
    content type (`application/octet-stream` for none). Egress: the release declares `bytes.egress` and
    the owner has \"Allow public file links\" on, else `404` with no hint whether the method exists, as
    for a method not marked `public_view`. `args` is the view's arguments as URL-encoded JSON (at most
    16 KiB of query; `400 BAD_QUERY`), `minIndex` an entry the view waits for (`503 NOT_CAUGHT_UP`).
    Also served in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-
    Origin: *`), so a browser's `<img>` reads it; every answer carries `Content-Security-Policy:
    sandbox; default-src 'none'` and `X-Content-Type-Options: nosniff`, and a success is cached at most
    60 s. A stream is logged in the egress log as `public` and is cut when the owner turns egress off. A
    read that reaches a marked method of an app this node holds open takes from 600 a minute per app on
    each node and 6,000 per node (`429 TOO_MANY_READS`); each default read is served through the app's
    leader, which carries the sum over nodes. A value is not logged or counted, so with the switch on up
    to about 37.5 MiB a minute per app per node (600 values of 64 KiB) leave unlogged; streams are
    logged. The operator rate-limits per client at the TLS front. A `HEAD` of a stream sends its headers
    only: no body, no stream slot, no log row. Anything short of a declaring app, a marked method and
    the switch on (as this node holds it) is the same `404`, before `args` is read and before a read
    token is taken. Any other method is `405`; `Range` is not supported.

    **Who:** anyone.

    Args:
        app (str):
        method (str):
        args (Union[Unset, str]):
        min_index (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
        method=method,
        args=args,
        min_index=min_index,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    method: str,
    *,
    client: Union[AuthenticatedClient, Client],
    args: Union[Unset, str] = UNSET,
    min_index: Union[Unset, int] = UNSET,
) -> Optional[Union[Error, File]]:
    r"""Read a public view

     A view the app's release marks `public_view`, run as an anonymous visitor with no credentials: a
    value answers as JSON (at most 64 KiB, `413 TOO_LARGE`), a stream as its bytes with the first file's
    content type (`application/octet-stream` for none). Egress: the release declares `bytes.egress` and
    the owner has \"Allow public file links\" on, else `404` with no hint whether the method exists, as
    for a method not marked `public_view`. `args` is the view's arguments as URL-encoded JSON (at most
    16 KiB of query; `400 BAD_QUERY`), `minIndex` an entry the view waits for (`503 NOT_CAUGHT_UP`).
    Also served in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-
    Origin: *`), so a browser's `<img>` reads it; every answer carries `Content-Security-Policy:
    sandbox; default-src 'none'` and `X-Content-Type-Options: nosniff`, and a success is cached at most
    60 s. A stream is logged in the egress log as `public` and is cut when the owner turns egress off. A
    read that reaches a marked method of an app this node holds open takes from 600 a minute per app on
    each node and 6,000 per node (`429 TOO_MANY_READS`); each default read is served through the app's
    leader, which carries the sum over nodes. A value is not logged or counted, so with the switch on up
    to about 37.5 MiB a minute per app per node (600 values of 64 KiB) leave unlogged; streams are
    logged. The operator rate-limits per client at the TLS front. A `HEAD` of a stream sends its headers
    only: no body, no stream slot, no log row. Anything short of a declaring app, a marked method and
    the switch on (as this node holds it) is the same `404`, before `args` is read and before a read
    token is taken. Any other method is `405`; `Range` is not supported.

    **Who:** anyone.

    Args:
        app (str):
        method (str):
        args (Union[Unset, str]):
        min_index (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return (
        await asyncio_detailed(
            app=app,
            method=method,
            client=client,
            args=args,
            min_index=min_index,
        )
    ).parsed
