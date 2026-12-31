from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.ops_groups import OpsGroups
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
        "url": "/ops/groups",
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, OpsGroups]]:
    if response.status_code == 200:
        response_200 = OpsGroups.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, OpsGroups]]:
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
) -> Response[Union[Error, OpsGroups]]:
    """The control-plane groups on this node

     Root, every tenant group (`key`: its organization) and every session group (`key`: its shard) this
    node hosts, by group id: this node's `role` in each (`leader`, `voter`, `learner`, `none`), the
    leader, members, `lastLog`, `applied`, `lag` (entries logged here and not yet applied) and
    `stateBytes` (what its state's rows take here) and `backup` (its newest backup, while this node
    backs it up; a session group has none). Ids and counts only, as this node sees them now. Two reads'
    `applied` give a group's entries per second; `after` is a group id.

    **Who:** the ops token.

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OpsGroups]]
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
) -> Optional[Union[Error, OpsGroups]]:
    """The control-plane groups on this node

     Root, every tenant group (`key`: its organization) and every session group (`key`: its shard) this
    node hosts, by group id: this node's `role` in each (`leader`, `voter`, `learner`, `none`), the
    leader, members, `lastLog`, `applied`, `lag` (entries logged here and not yet applied) and
    `stateBytes` (what its state's rows take here) and `backup` (its newest backup, while this node
    backs it up; a session group has none). Ids and counts only, as this node sees them now. Two reads'
    `applied` give a group's entries per second; `after` is a group id.

    **Who:** the ops token.

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OpsGroups]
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
) -> Response[Union[Error, OpsGroups]]:
    """The control-plane groups on this node

     Root, every tenant group (`key`: its organization) and every session group (`key`: its shard) this
    node hosts, by group id: this node's `role` in each (`leader`, `voter`, `learner`, `none`), the
    leader, members, `lastLog`, `applied`, `lag` (entries logged here and not yet applied) and
    `stateBytes` (what its state's rows take here) and `backup` (its newest backup, while this node
    backs it up; a session group has none). Ids and counts only, as this node sees them now. Two reads'
    `applied` give a group's entries per second; `after` is a group id.

    **Who:** the ops token.

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OpsGroups]]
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
) -> Optional[Union[Error, OpsGroups]]:
    """The control-plane groups on this node

     Root, every tenant group (`key`: its organization) and every session group (`key`: its shard) this
    node hosts, by group id: this node's `role` in each (`leader`, `voter`, `learner`, `none`), the
    leader, members, `lastLog`, `applied`, `lag` (entries logged here and not yet applied) and
    `stateBytes` (what its state's rows take here) and `backup` (its newest backup, while this node
    backs it up; a session group has none). Ids and counts only, as this node sees them now. Two reads'
    `applied` give a group's entries per second; `after` is a group id.

    **Who:** the ops token.

    Args:
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OpsGroups]
    """

    return (
        await asyncio_detailed(
            client=client,
            cursor=cursor,
            limit=limit,
        )
    ).parsed
