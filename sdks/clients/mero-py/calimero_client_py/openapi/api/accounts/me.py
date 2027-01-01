from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.account_view import AccountView
from ...models.error import Error
from typing import cast


def _get_kwargs() -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/auth/me",
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AccountView, Error]]:
    if response.status_code == 200:
        response_200 = AccountView.from_dict(response.json())

        return response_200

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
) -> Response[Union[AccountView, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
) -> Response[Union[AccountView, Error]]:
    """The caller's account

     The account, its passkeys (with `addedAt` and `lastSignInAt`), organizations (a sign-up makes none;
    `personal` is always false, kept for older clients), recovery state, and how the caller came
    (`via`). A session opened on an instance's own site reads the account's id and name and that
    instance's organization alone: `passkeys` empty, no recovery state. An API key scoped to `methods` reads only the account's id and name. The listing is read from root's
    mirror of each organization on every node, one that holds a copy included, so it can trail a
    membership change by the mirror's lag.

    **Who:** signed in (a session or an API key).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AccountView, Error]]
    """

    kwargs = _get_kwargs()

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient,
) -> Optional[Union[AccountView, Error]]:
    """The caller's account

     The account, its passkeys (with `addedAt` and `lastSignInAt`), organizations (a sign-up makes none;
    `personal` is always false, kept for older clients), recovery state, and how the caller came
    (`via`). A session opened on an instance's own site reads the account's id and name and that
    instance's organization alone: `passkeys` empty, no recovery state. An API key scoped to `methods` reads only the account's id and name. The listing is read from root's
    mirror of each organization on every node, one that holds a copy included, so it can trail a
    membership change by the mirror's lag.

    **Who:** signed in (a session or an API key).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AccountView, Error]
    """

    return sync_detailed(
        client=client,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
) -> Response[Union[AccountView, Error]]:
    """The caller's account

     The account, its passkeys (with `addedAt` and `lastSignInAt`), organizations (a sign-up makes none;
    `personal` is always false, kept for older clients), recovery state, and how the caller came
    (`via`). A session opened on an instance's own site reads the account's id and name and that
    instance's organization alone: `passkeys` empty, no recovery state. An API key scoped to `methods` reads only the account's id and name. The listing is read from root's
    mirror of each organization on every node, one that holds a copy included, so it can trail a
    membership change by the mirror's lag.

    **Who:** signed in (a session or an API key).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AccountView, Error]]
    """

    kwargs = _get_kwargs()

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
) -> Optional[Union[AccountView, Error]]:
    """The caller's account

     The account, its passkeys (with `addedAt` and `lastSignInAt`), organizations (a sign-up makes none;
    `personal` is always false, kept for older clients), recovery state, and how the caller came
    (`via`). A session opened on an instance's own site reads the account's id and name and that
    instance's organization alone: `passkeys` empty, no recovery state. An API key scoped to `methods` reads only the account's id and name. The listing is read from root's
    mirror of each organization on every node, one that holds a copy included, so it can trail a
    membership change by the mirror's lag.

    **Who:** signed in (a session or an API key).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AccountView, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
        )
    ).parsed
