from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.undo_view import UndoView
from typing import cast


def _get_kwargs(
    app: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/undo".format(
            app=app,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, UndoView]]:
    if response.status_code == 200:
        response_200 = UndoView.from_dict(response.json())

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
) -> Response[Union[Error, UndoView]]:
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
) -> Response[Union[Error, UndoView]]:
    """The upgrade an app may undo

     `apps` is the app and at most `MAX_USES` (16) members, so not paged. For whoever may read the app.
    `available`: whether an owner or admin may undo its last upgrade now (within a week of it, while it
    runs what the upgrade moved it to, its restore point's node answering, and no check having found a
    file of it missing); else `reason` says why. It reads no file: each app's `files` says how far the
    check is that an undo starts, and only `checked` that all are there. `apps`: the app, and the
    members its unit's upgrade moved with it, each with what the undo may lose: the restore point is the
    state just before the upgrade, so whatever the app wrote since is gone.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, UndoView]]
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
) -> Optional[Union[Error, UndoView]]:
    """The upgrade an app may undo

     `apps` is the app and at most `MAX_USES` (16) members, so not paged. For whoever may read the app.
    `available`: whether an owner or admin may undo its last upgrade now (within a week of it, while it
    runs what the upgrade moved it to, its restore point's node answering, and no check having found a
    file of it missing); else `reason` says why. It reads no file: each app's `files` says how far the
    check is that an undo starts, and only `checked` that all are there. `apps`: the app, and the
    members its unit's upgrade moved with it, each with what the undo may lose: the restore point is the
    state just before the upgrade, so whatever the app wrote since is gone.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, UndoView]
    """

    return sync_detailed(
        app=app,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, UndoView]]:
    """The upgrade an app may undo

     `apps` is the app and at most `MAX_USES` (16) members, so not paged. For whoever may read the app.
    `available`: whether an owner or admin may undo its last upgrade now (within a week of it, while it
    runs what the upgrade moved it to, its restore point's node answering, and no check having found a
    file of it missing); else `reason` says why. It reads no file: each app's `files` says how far the
    check is that an undo starts, and only `checked` that all are there. `apps`: the app, and the
    members its unit's upgrade moved with it, each with what the undo may lose: the restore point is the
    state just before the upgrade, so whatever the app wrote since is gone.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, UndoView]]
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
) -> Optional[Union[Error, UndoView]]:
    """The upgrade an app may undo

     `apps` is the app and at most `MAX_USES` (16) members, so not paged. For whoever may read the app.
    `available`: whether an owner or admin may undo its last upgrade now (within a week of it, while it
    runs what the upgrade moved it to, its restore point's node answering, and no check having found a
    file of it missing); else `reason` says why. It reads no file: each app's `files` says how far the
    check is that an undo starts, and only `checked` that all are there. `apps`: the app, and the
    members its unit's upgrade moved with it, each with what the undo may lose: the restore point is the
    state just before the upgrade, so whatever the app wrote since is gone.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, UndoView]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
        )
    ).parsed
