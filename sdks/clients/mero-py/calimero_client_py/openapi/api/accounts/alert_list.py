from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.alert_list import AlertList
from ...models.error import Error
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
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
        "url": "/auth/alerts",
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AlertList, Error]]:
    if response.status_code == 200:
        response_200 = AlertList.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[AlertList, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[AlertList, Error]]:
    """The account's security alerts

     Newest first, the last 100: passkeys added, removed or waiting to be, the recovery code set,
    replaced or removed, API keys made, recoveries started, cancelled or finished. Every passkey session
    reads them, one bound to an app's frontend included; never an API key, nor a session opened on an
    instance's own site. Kept from cluster version 1.0.2. There is no email: an account has no contact
    address, so clients show these.

    **Who:** a passkey session (an API key is refused).

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AlertList, Error]]
    """

    kwargs = _get_kwargs(
        cursor=cursor,
        limit=limit,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[AlertList, Error]]:
    """The account's security alerts

     Newest first, the last 100: passkeys added, removed or waiting to be, the recovery code set,
    replaced or removed, API keys made, recoveries started, cancelled or finished. Every passkey session
    reads them, one bound to an app's frontend included; never an API key, nor a session opened on an
    instance's own site. Kept from cluster version 1.0.2. There is no email: an account has no contact
    address, so clients show these.

    **Who:** a passkey session (an API key is refused).

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AlertList, Error]
    """

    return sync_detailed(
        client=client,
        cursor=cursor,
        limit=limit,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[AlertList, Error]]:
    """The account's security alerts

     Newest first, the last 100: passkeys added, removed or waiting to be, the recovery code set,
    replaced or removed, API keys made, recoveries started, cancelled or finished. Every passkey session
    reads them, one bound to an app's frontend included; never an API key, nor a session opened on an
    instance's own site. Kept from cluster version 1.0.2. There is no email: an account has no contact
    address, so clients show these.

    **Who:** a passkey session (an API key is refused).

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AlertList, Error]]
    """

    kwargs = _get_kwargs(
        cursor=cursor,
        limit=limit,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[AlertList, Error]]:
    """The account's security alerts

     Newest first, the last 100: passkeys added, removed or waiting to be, the recovery code set,
    replaced or removed, API keys made, recoveries started, cancelled or finished. Every passkey session
    reads them, one bound to an app's frontend included; never an API key, nor a session opened on an
    instance's own site. Kept from cluster version 1.0.2. There is no email: an account has no contact
    address, so clients show these.

    **Who:** a passkey session (an API key is refused).

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AlertList, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            cursor=cursor,
            limit=limit,
        )
    ).parsed
