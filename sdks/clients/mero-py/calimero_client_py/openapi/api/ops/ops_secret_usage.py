from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.operator_secret_usage import OperatorSecretUsage
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    name: str,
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
        "url": "/ops/secrets/{name}/usage".format(
            name=name,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, OperatorSecretUsage]]:
    if response.status_code == 200:
        response_200 = OperatorSecretUsage.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, OperatorSecretUsage]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[Error, OperatorSecretUsage]]:
    """What each grantee spent with an operator's secret this month

     On fresh state: in all (`total`) and for each grantee, the requests sent carrying the secret and the
    units its runs reported, under each pattern of its limits, this UTC month, as the system log holds
    them (each node logs its runs' use every 10 s); `404` when the operator holds none of that name.

    **Who:** the ops token.

    Args:
        name (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretUsage]]
    """

    kwargs = _get_kwargs(
        name=name,
        cursor=cursor,
        limit=limit,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    name: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[Error, OperatorSecretUsage]]:
    """What each grantee spent with an operator's secret this month

     On fresh state: in all (`total`) and for each grantee, the requests sent carrying the secret and the
    units its runs reported, under each pattern of its limits, this UTC month, as the system log holds
    them (each node logs its runs' use every 10 s); `404` when the operator holds none of that name.

    **Who:** the ops token.

    Args:
        name (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretUsage]
    """

    return sync_detailed(
        name=name,
        client=client,
        cursor=cursor,
        limit=limit,
    ).parsed


async def asyncio_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[Error, OperatorSecretUsage]]:
    """What each grantee spent with an operator's secret this month

     On fresh state: in all (`total`) and for each grantee, the requests sent carrying the secret and the
    units its runs reported, under each pattern of its limits, this UTC month, as the system log holds
    them (each node logs its runs' use every 10 s); `404` when the operator holds none of that name.

    **Who:** the ops token.

    Args:
        name (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretUsage]]
    """

    kwargs = _get_kwargs(
        name=name,
        cursor=cursor,
        limit=limit,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    name: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[Error, OperatorSecretUsage]]:
    """What each grantee spent with an operator's secret this month

     On fresh state: in all (`total`) and for each grantee, the requests sent carrying the secret and the
    units its runs reported, under each pattern of its limits, this UTC month, as the system log holds
    them (each node logs its runs' use every 10 s); `404` when the operator holds none of that name.

    **Who:** the ops token.

    Args:
        name (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretUsage]
    """

    return (
        await asyncio_detailed(
            name=name,
            client=client,
            cursor=cursor,
            limit=limit,
        )
    ).parsed
