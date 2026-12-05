from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.view_result import ViewResult
from ...models.views_body import ViewsBody
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: ViewsBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/views".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, ViewResult]]:
    if response.status_code == 200:
        response_200 = ViewResult.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 422:
        response_422 = Error.from_dict(response.json())

        return response_422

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
) -> Response[Union[Error, ViewResult]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    body: ViewsBody,
) -> Response[Union[Error, ViewResult]]:
    r"""Read with a view method

     Read linearizably (`consistency: \"strong\"`, the default; any value but `\"stale\"` reads as it):
    the replica answering waits until it applied the index the app's leader names once it confirmed it
    leads, and sends the view to the leader if it cannot catch up; or (`\"stale\"`) on the replica
    answering, as it stands; `minIndex` waits until the replica applied it (`503 NOT_CAUGHT_UP`).
    `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET
    /apps/{app}/abi`, or its OpenAPI document) types them. A view that answers a stream of byte parts
    (`bytes.answer-stream`) is answered not with a `ViewResult` but with `Content-Type:
    application/vnd.calimero.stream`: a 4-byte big-endian length and that many bytes of JSON record (`{
    size, pieces: [{ segment, segmentLen, offset, len }] }`: the total length and each piece's segment
    hash as stored), then the bytes of the pieces in order, then the 32-byte SHA-256 of those bytes. A
    client checks each whole segment against its stored hash as it arrives, and the trailer at the end,
    which alone confirms a ranged piece; a body that ends before the trailer is cut short. A node serves
    at most 16 streams at once, 4 to one account, 2 to the callers of one app that have no account and 8
    to one app (`503 BUSY` past the first, `429 RATE_LIMITED` past a share, with `Retry-After`), sends
    at most 256 KiB at a time, drops a reader that takes nothing for 30 seconds and cuts a stream that
    lasts longer than 60 seconds plus its size at 64 KiB a second; an answer whose distinct segments are
    longer than the bytes it sends plus 64 MiB is `422 STREAM_TOO_SPARSE`; the view's own value is
    dropped, and the stream goes to whoever the view answered.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (ViewsBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, ViewResult]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    body: ViewsBody,
) -> Optional[Union[Error, ViewResult]]:
    r"""Read with a view method

     Read linearizably (`consistency: \"strong\"`, the default; any value but `\"stale\"` reads as it):
    the replica answering waits until it applied the index the app's leader names once it confirmed it
    leads, and sends the view to the leader if it cannot catch up; or (`\"stale\"`) on the replica
    answering, as it stands; `minIndex` waits until the replica applied it (`503 NOT_CAUGHT_UP`).
    `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET
    /apps/{app}/abi`, or its OpenAPI document) types them. A view that answers a stream of byte parts
    (`bytes.answer-stream`) is answered not with a `ViewResult` but with `Content-Type:
    application/vnd.calimero.stream`: a 4-byte big-endian length and that many bytes of JSON record (`{
    size, pieces: [{ segment, segmentLen, offset, len }] }`: the total length and each piece's segment
    hash as stored), then the bytes of the pieces in order, then the 32-byte SHA-256 of those bytes. A
    client checks each whole segment against its stored hash as it arrives, and the trailer at the end,
    which alone confirms a ranged piece; a body that ends before the trailer is cut short. A node serves
    at most 16 streams at once, 4 to one account, 2 to the callers of one app that have no account and 8
    to one app (`503 BUSY` past the first, `429 RATE_LIMITED` past a share, with `Retry-After`), sends
    at most 256 KiB at a time, drops a reader that takes nothing for 30 seconds and cuts a stream that
    lasts longer than 60 seconds plus its size at 64 KiB a second; an answer whose distinct segments are
    longer than the bytes it sends plus 64 MiB is `422 STREAM_TOO_SPARSE`; the view's own value is
    dropped, and the stream goes to whoever the view answered.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (ViewsBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, ViewResult]
    """

    return sync_detailed(
        app=app,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    body: ViewsBody,
) -> Response[Union[Error, ViewResult]]:
    r"""Read with a view method

     Read linearizably (`consistency: \"strong\"`, the default; any value but `\"stale\"` reads as it):
    the replica answering waits until it applied the index the app's leader names once it confirmed it
    leads, and sends the view to the leader if it cannot catch up; or (`\"stale\"`) on the replica
    answering, as it stands; `minIndex` waits until the replica applied it (`503 NOT_CAUGHT_UP`).
    `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET
    /apps/{app}/abi`, or its OpenAPI document) types them. A view that answers a stream of byte parts
    (`bytes.answer-stream`) is answered not with a `ViewResult` but with `Content-Type:
    application/vnd.calimero.stream`: a 4-byte big-endian length and that many bytes of JSON record (`{
    size, pieces: [{ segment, segmentLen, offset, len }] }`: the total length and each piece's segment
    hash as stored), then the bytes of the pieces in order, then the 32-byte SHA-256 of those bytes. A
    client checks each whole segment against its stored hash as it arrives, and the trailer at the end,
    which alone confirms a ranged piece; a body that ends before the trailer is cut short. A node serves
    at most 16 streams at once, 4 to one account, 2 to the callers of one app that have no account and 8
    to one app (`503 BUSY` past the first, `429 RATE_LIMITED` past a share, with `Retry-After`), sends
    at most 256 KiB at a time, drops a reader that takes nothing for 30 seconds and cuts a stream that
    lasts longer than 60 seconds plus its size at 64 KiB a second; an answer whose distinct segments are
    longer than the bytes it sends plus 64 MiB is `422 STREAM_TOO_SPARSE`; the view's own value is
    dropped, and the stream goes to whoever the view answered.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (ViewsBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, ViewResult]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    body: ViewsBody,
) -> Optional[Union[Error, ViewResult]]:
    r"""Read with a view method

     Read linearizably (`consistency: \"strong\"`, the default; any value but `\"stale\"` reads as it):
    the replica answering waits until it applied the index the app's leader names once it confirmed it
    leads, and sends the view to the leader if it cannot catch up; or (`\"stale\"`) on the replica
    answering, as it stands; `minIndex` waits until the replica applied it (`503 NOT_CAUGHT_UP`).
    `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET
    /apps/{app}/abi`, or its OpenAPI document) types them. A view that answers a stream of byte parts
    (`bytes.answer-stream`) is answered not with a `ViewResult` but with `Content-Type:
    application/vnd.calimero.stream`: a 4-byte big-endian length and that many bytes of JSON record (`{
    size, pieces: [{ segment, segmentLen, offset, len }] }`: the total length and each piece's segment
    hash as stored), then the bytes of the pieces in order, then the 32-byte SHA-256 of those bytes. A
    client checks each whole segment against its stored hash as it arrives, and the trailer at the end,
    which alone confirms a ranged piece; a body that ends before the trailer is cut short. A node serves
    at most 16 streams at once, 4 to one account, 2 to the callers of one app that have no account and 8
    to one app (`503 BUSY` past the first, `429 RATE_LIMITED` past a share, with `Retry-After`), sends
    at most 256 KiB at a time, drops a reader that takes nothing for 30 seconds and cuts a stream that
    lasts longer than 60 seconds plus its size at 64 KiB a second; an answer whose distinct segments are
    longer than the bytes it sends plus 64 MiB is `422 STREAM_TOO_SPARSE`; the view's own value is
    dropped, and the stream goes to whoever the view answered.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (ViewsBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, ViewResult]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
