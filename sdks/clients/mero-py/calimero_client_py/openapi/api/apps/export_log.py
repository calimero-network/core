from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.bytes_egress_log import BytesEgressLog
from ...models.error import Error
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    *,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["cursor"] = cursor

    params["limit"] = limit

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/export/log".format(
            app=app,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[BytesEgressLog, Error]]:
    if response.status_code == 200:
        response_200 = BytesEgressLog.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

    if response.status_code == 403:
        response_403 = Error.from_dict(response.json())

        return response_403

    if response.status_code == 404:
        response_404 = Error.from_dict(response.json())

        return response_404

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[BytesEgressLog, Error]]:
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
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[BytesEgressLog, Error]]:
    """An app's export log

     Every export made through `POST /apps/{app}/export` and `POST /apps/{app}/export/{reference}` by the
    app's owner or an organization member, as core logged it before any byte left (the app cannot write
    or drop a row), the last 1,000 (a single-file row goes before a whole-export row), with `by` as
    `account:<id>`, `refs` the file's id or for a whole export the state's SHA-256 followed by the first
    files, and `bytes`; the egress log holds none of them. The app's owner or an admin of its
    organization, and every member of a joint account that is either.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[BytesEgressLog, Error]]
    """

    kwargs = _get_kwargs(
        app=app,
        cursor=cursor,
        limit=limit,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[BytesEgressLog, Error]]:
    """An app's export log

     Every export made through `POST /apps/{app}/export` and `POST /apps/{app}/export/{reference}` by the
    app's owner or an organization member, as core logged it before any byte left (the app cannot write
    or drop a row), the last 1,000 (a single-file row goes before a whole-export row), with `by` as
    `account:<id>`, `refs` the file's id or for a whole export the state's SHA-256 followed by the first
    files, and `bytes`; the egress log holds none of them. The app's owner or an admin of its
    organization, and every member of a joint account that is either.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[BytesEgressLog, Error]
    """

    return sync_detailed(
        app=app,
        client=client,
        cursor=cursor,
        limit=limit,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[BytesEgressLog, Error]]:
    """An app's export log

     Every export made through `POST /apps/{app}/export` and `POST /apps/{app}/export/{reference}` by the
    app's owner or an organization member, as core logged it before any byte left (the app cannot write
    or drop a row), the last 1,000 (a single-file row goes before a whole-export row), with `by` as
    `account:<id>`, `refs` the file's id or for a whole export the state's SHA-256 followed by the first
    files, and `bytes`; the egress log holds none of them. The app's owner or an admin of its
    organization, and every member of a joint account that is either.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[BytesEgressLog, Error]]
    """

    kwargs = _get_kwargs(
        app=app,
        cursor=cursor,
        limit=limit,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[BytesEgressLog, Error]]:
    """An app's export log

     Every export made through `POST /apps/{app}/export` and `POST /apps/{app}/export/{reference}` by the
    app's owner or an organization member, as core logged it before any byte left (the app cannot write
    or drop a row), the last 1,000 (a single-file row goes before a whole-export row), with `by` as
    `account:<id>`, `refs` the file's id or for a whole export the state's SHA-256 followed by the first
    files, and `bytes`; the egress log holds none of them. The app's owner or an admin of its
    organization, and every member of a joint account that is either.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[BytesEgressLog, Error]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            cursor=cursor,
            limit=limit,
        )
    ).parsed
