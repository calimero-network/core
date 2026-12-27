from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.backup_written import BackupWritten
from ...models.error import Error
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    *,
    all_: Union[Unset, bool] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["all"] = all_

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/ops/backup",
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[BackupWritten, Error]]:
    if response.status_code == 200:
        response_200 = BackupWritten.from_dict(response.json())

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

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[BackupWritten, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    all_: Union[Unset, bool] = UNSET,
) -> Response[Union[BackupWritten, Error]]:
    """Snapshot the groups this node backs up

     Into `--backup-dir`. A follower that is up to date backs an app up (`backedUpBy` in `GET
    /ops/status` names it), so its leader does not. With `all=true`, every group this node holds, leader
    or not: what a node of a cluster that lost a majority still has, to found the cluster again from
    (`merod --bootstrap --restore-from`). `written`: how many snapshots it wrote; `backedUp`, `skipped`
    and `behind` name the groups it backed up, the ones the node stopped holding or backing up while it
    ran, holds nothing of yet, left to their leader, which answered while this node's copy was behind,
    or follows and is behind the leader of (skipped, not an error), and the ones backed up from a
    snapshot behind what the node applied. It answers once the states are written: `filesWaiting` counts
    the pieces of files the node's next passes have yet to copy. Any other group's failure fails the
    backup. One asked for while an earlier one asked for still runs is refused.

    **Who:** the ops token.

    Args:
        all_ (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[BackupWritten, Error]]
    """

    kwargs = _get_kwargs(
        all_=all_,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient,
    all_: Union[Unset, bool] = UNSET,
) -> Optional[Union[BackupWritten, Error]]:
    """Snapshot the groups this node backs up

     Into `--backup-dir`. A follower that is up to date backs an app up (`backedUpBy` in `GET
    /ops/status` names it), so its leader does not. With `all=true`, every group this node holds, leader
    or not: what a node of a cluster that lost a majority still has, to found the cluster again from
    (`merod --bootstrap --restore-from`). `written`: how many snapshots it wrote; `backedUp`, `skipped`
    and `behind` name the groups it backed up, the ones the node stopped holding or backing up while it
    ran, holds nothing of yet, left to their leader, which answered while this node's copy was behind,
    or follows and is behind the leader of (skipped, not an error), and the ones backed up from a
    snapshot behind what the node applied. It answers once the states are written: `filesWaiting` counts
    the pieces of files the node's next passes have yet to copy. Any other group's failure fails the
    backup. One asked for while an earlier one asked for still runs is refused.

    **Who:** the ops token.

    Args:
        all_ (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[BackupWritten, Error]
    """

    return sync_detailed(
        client=client,
        all_=all_,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    all_: Union[Unset, bool] = UNSET,
) -> Response[Union[BackupWritten, Error]]:
    """Snapshot the groups this node backs up

     Into `--backup-dir`. A follower that is up to date backs an app up (`backedUpBy` in `GET
    /ops/status` names it), so its leader does not. With `all=true`, every group this node holds, leader
    or not: what a node of a cluster that lost a majority still has, to found the cluster again from
    (`merod --bootstrap --restore-from`). `written`: how many snapshots it wrote; `backedUp`, `skipped`
    and `behind` name the groups it backed up, the ones the node stopped holding or backing up while it
    ran, holds nothing of yet, left to their leader, which answered while this node's copy was behind,
    or follows and is behind the leader of (skipped, not an error), and the ones backed up from a
    snapshot behind what the node applied. It answers once the states are written: `filesWaiting` counts
    the pieces of files the node's next passes have yet to copy. Any other group's failure fails the
    backup. One asked for while an earlier one asked for still runs is refused.

    **Who:** the ops token.

    Args:
        all_ (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[BackupWritten, Error]]
    """

    kwargs = _get_kwargs(
        all_=all_,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    all_: Union[Unset, bool] = UNSET,
) -> Optional[Union[BackupWritten, Error]]:
    """Snapshot the groups this node backs up

     Into `--backup-dir`. A follower that is up to date backs an app up (`backedUpBy` in `GET
    /ops/status` names it), so its leader does not. With `all=true`, every group this node holds, leader
    or not: what a node of a cluster that lost a majority still has, to found the cluster again from
    (`merod --bootstrap --restore-from`). `written`: how many snapshots it wrote; `backedUp`, `skipped`
    and `behind` name the groups it backed up, the ones the node stopped holding or backing up while it
    ran, holds nothing of yet, left to their leader, which answered while this node's copy was behind,
    or follows and is behind the leader of (skipped, not an error), and the ones backed up from a
    snapshot behind what the node applied. It answers once the states are written: `filesWaiting` counts
    the pieces of files the node's next passes have yet to copy. Any other group's failure fails the
    backup. One asked for while an earlier one asked for still runs is refused.

    **Who:** the ops token.

    Args:
        all_ (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[BackupWritten, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            all_=all_,
        )
    ).parsed
