from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...types import File, FileTypes
from io import BytesIO
from typing import cast


def _get_kwargs(
    app: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/export".format(
            app=app,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, File]]:
    if response.status_code == 200:
        response_200 = File(payload=BytesIO(response.content))

        return response_200

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

    if response.status_code == 404:
        response_404 = Error.from_dict(response.json())

        return response_404

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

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
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, File]]:
    """Export the whole app

     The owner and the organization's members, 30 a minute per account, one at a time per app (`503
    BUSY`). No app code runs, and the egress switch does not apply. Answers `Content-Type:
    application/vnd.calimero.stream` as a streamed view does (its record, the bytes, the SHA-256
    trailer), and the record also carries `manifest`: `{ app, index, atMs, state, refs }`, the log index
    the export is taken at, the app's state as a file of rows (`state`: id, size, SHA-256, segments) and
    each file the app holds that may leave (`refs`: id, size, SHA-256, `contentType`, segments). The
    bytes are the state, then each ref in the manifest's order; a segment that cannot be had ends the
    body with an error, so a cut stream never looks whole. Never in the export: secrets, run scopes,
    run-scoped files, a run's logs and files a pipeline run holds. A node that does not host the app
    answers `503`; so does one that cannot show the member is still one.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, File]]:
    """Export the whole app

     The owner and the organization's members, 30 a minute per account, one at a time per app (`503
    BUSY`). No app code runs, and the egress switch does not apply. Answers `Content-Type:
    application/vnd.calimero.stream` as a streamed view does (its record, the bytes, the SHA-256
    trailer), and the record also carries `manifest`: `{ app, index, atMs, state, refs }`, the log index
    the export is taken at, the app's state as a file of rows (`state`: id, size, SHA-256, segments) and
    each file the app holds that may leave (`refs`: id, size, SHA-256, `contentType`, segments). The
    bytes are the state, then each ref in the manifest's order; a segment that cannot be had ends the
    body with an error, so a cut stream never looks whole. Never in the export: secrets, run scopes,
    run-scoped files, a run's logs and files a pipeline run holds. A node that does not host the app
    answers `503`; so does one that cannot show the member is still one.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return sync_detailed(
        app=app,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, File]]:
    """Export the whole app

     The owner and the organization's members, 30 a minute per account, one at a time per app (`503
    BUSY`). No app code runs, and the egress switch does not apply. Answers `Content-Type:
    application/vnd.calimero.stream` as a streamed view does (its record, the bytes, the SHA-256
    trailer), and the record also carries `manifest`: `{ app, index, atMs, state, refs }`, the log index
    the export is taken at, the app's state as a file of rows (`state`: id, size, SHA-256, segments) and
    each file the app holds that may leave (`refs`: id, size, SHA-256, `contentType`, segments). The
    bytes are the state, then each ref in the manifest's order; a segment that cannot be had ends the
    body with an error, so a cut stream never looks whole. Never in the export: secrets, run scopes,
    run-scoped files, a run's logs and files a pipeline run holds. A node that does not host the app
    answers `503`; so does one that cannot show the member is still one.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, File]]:
    """Export the whole app

     The owner and the organization's members, 30 a minute per account, one at a time per app (`503
    BUSY`). No app code runs, and the egress switch does not apply. Answers `Content-Type:
    application/vnd.calimero.stream` as a streamed view does (its record, the bytes, the SHA-256
    trailer), and the record also carries `manifest`: `{ app, index, atMs, state, refs }`, the log index
    the export is taken at, the app's state as a file of rows (`state`: id, size, SHA-256, segments) and
    each file the app holds that may leave (`refs`: id, size, SHA-256, `contentType`, segments). The
    bytes are the state, then each ref in the manifest's order; a segment that cannot be had ends the
    body with an error, so a cut stream never looks whole. Never in the export: secrets, run scopes,
    run-scoped files, a run's logs and files a pipeline run holds. A node that does not host the app
    answers `503`; so does one that cannot show the member is still one.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
        )
    ).parsed
