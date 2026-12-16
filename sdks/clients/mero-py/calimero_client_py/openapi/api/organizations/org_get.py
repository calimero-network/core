from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.org import Org
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    org: str,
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
        "url": "/orgs/{org}".format(
            org=org,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, Org]]:
    if response.status_code == 200:
        response_200 = Org.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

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
) -> Response[Union[Error, Org]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    org: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[Error, Org]]:
    """One organization

     As the directory records it, with only the teams the caller reaches or manages and the people they
    see; and its `mode` (from its app teams), the accounts that may approve its releases
    (`releaseApprovers`), the keys it publishes under (`publishes`), and `newWorkStopped`: the release
    whose passed deadline stops new work in it (`after`, RFC 3339), `null` when none does. All its teams
    (at most `MAX_TEAMS_PER_ORG`) are in every page; its people (`members`, `capabilities`,
    `memberMetadata`, `allApps`) come `limit` at a time, by account (the caller's own rows are in every
    page), and `next` is the `cursor` of the next page, `null` on the last.

    **Who:** signed in (a session or an API key).

    Args:
        org (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, Org]]
    """

    kwargs = _get_kwargs(
        org=org,
        cursor=cursor,
        limit=limit,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    org: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[Error, Org]]:
    """One organization

     As the directory records it, with only the teams the caller reaches or manages and the people they
    see; and its `mode` (from its app teams), the accounts that may approve its releases
    (`releaseApprovers`), the keys it publishes under (`publishes`), and `newWorkStopped`: the release
    whose passed deadline stops new work in it (`after`, RFC 3339), `null` when none does. All its teams
    (at most `MAX_TEAMS_PER_ORG`) are in every page; its people (`members`, `capabilities`,
    `memberMetadata`, `allApps`) come `limit` at a time, by account (the caller's own rows are in every
    page), and `next` is the `cursor` of the next page, `null` on the last.

    **Who:** signed in (a session or an API key).

    Args:
        org (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, Org]
    """

    return sync_detailed(
        org=org,
        client=client,
        cursor=cursor,
        limit=limit,
    ).parsed


async def asyncio_detailed(
    org: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[Error, Org]]:
    """One organization

     As the directory records it, with only the teams the caller reaches or manages and the people they
    see; and its `mode` (from its app teams), the accounts that may approve its releases
    (`releaseApprovers`), the keys it publishes under (`publishes`), and `newWorkStopped`: the release
    whose passed deadline stops new work in it (`after`, RFC 3339), `null` when none does. All its teams
    (at most `MAX_TEAMS_PER_ORG`) are in every page; its people (`members`, `capabilities`,
    `memberMetadata`, `allApps`) come `limit` at a time, by account (the caller's own rows are in every
    page), and `next` is the `cursor` of the next page, `null` on the last.

    **Who:** signed in (a session or an API key).

    Args:
        org (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, Org]]
    """

    kwargs = _get_kwargs(
        org=org,
        cursor=cursor,
        limit=limit,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    org: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[Error, Org]]:
    """One organization

     As the directory records it, with only the teams the caller reaches or manages and the people they
    see; and its `mode` (from its app teams), the accounts that may approve its releases
    (`releaseApprovers`), the keys it publishes under (`publishes`), and `newWorkStopped`: the release
    whose passed deadline stops new work in it (`after`, RFC 3339), `null` when none does. All its teams
    (at most `MAX_TEAMS_PER_ORG`) are in every page; its people (`members`, `capabilities`,
    `memberMetadata`, `allApps`) come `limit` at a time, by account (the caller's own rows are in every
    page), and `next` is the `cursor` of the next page, `null` on the last.

    **Who:** signed in (a session or an API key).

    Args:
        org (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, Org]
    """

    return (
        await asyncio_detailed(
            org=org,
            client=client,
            cursor=cursor,
            limit=limit,
        )
    ).parsed
