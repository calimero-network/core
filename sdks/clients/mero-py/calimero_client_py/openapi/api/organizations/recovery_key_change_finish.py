from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.recovery_key_change_finish_response_200 import (
    RecoveryKeyChangeFinishResponse200,
)
from typing import cast


def _get_kwargs(
    org: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/orgs/{org}/recovery/rotation/finish".format(
            org=org,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, RecoveryKeyChangeFinishResponse200]]:
    if response.status_code == 200:
        response_200 = RecoveryKeyChangeFinishResponse200.from_dict(response.json())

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

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, RecoveryKeyChangeFinishResponse200]]:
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
) -> Response[Union[Error, RecoveryKeyChangeFinishResponse200]]:
    """Finish a recovery key change

     The owner, once its `readyAt` passed: the new key (or none) replaces the old and ends a recovery
    under way with it. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        org (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, RecoveryKeyChangeFinishResponse200]]
    """

    kwargs = _get_kwargs(
        org=org,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    org: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, RecoveryKeyChangeFinishResponse200]]:
    """Finish a recovery key change

     The owner, once its `readyAt` passed: the new key (or none) replaces the old and ends a recovery
    under way with it. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        org (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, RecoveryKeyChangeFinishResponse200]
    """

    return sync_detailed(
        org=org,
        client=client,
    ).parsed


async def asyncio_detailed(
    org: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, RecoveryKeyChangeFinishResponse200]]:
    """Finish a recovery key change

     The owner, once its `readyAt` passed: the new key (or none) replaces the old and ends a recovery
    under way with it. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        org (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, RecoveryKeyChangeFinishResponse200]]
    """

    kwargs = _get_kwargs(
        org=org,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    org: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, RecoveryKeyChangeFinishResponse200]]:
    """Finish a recovery key change

     The owner, once its `readyAt` passed: the new key (or none) replaces the old and ends a recovery
    under way with it. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        org (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, RecoveryKeyChangeFinishResponse200]
    """

    return (
        await asyncio_detailed(
            org=org,
            client=client,
        )
    ).parsed
