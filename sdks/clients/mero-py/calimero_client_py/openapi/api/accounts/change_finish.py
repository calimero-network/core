from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.change_finish_body import ChangeFinishBody
from ...models.change_finish_response_200 import ChangeFinishResponse200
from ...models.error import Error
from typing import cast


def _get_kwargs(
    *,
    body: ChangeFinishBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/auth/changes/finish",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[ChangeFinishResponse200, Error]]:
    if response.status_code == 200:
        response_200 = ChangeFinishResponse200.from_dict(response.json())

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

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[ChangeFinishResponse200, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: ChangeFinishBody,
) -> Response[Union[ChangeFinishResponse200, Error]]:
    """Finish a change that waited

     Once its `readyAt` passed, with no passkey: the passkey goes with its sessions, or the code is
    replaced or removed. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        body (ChangeFinishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[ChangeFinishResponse200, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient,
    body: ChangeFinishBody,
) -> Optional[Union[ChangeFinishResponse200, Error]]:
    """Finish a change that waited

     Once its `readyAt` passed, with no passkey: the passkey goes with its sessions, or the code is
    replaced or removed. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        body (ChangeFinishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[ChangeFinishResponse200, Error]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: ChangeFinishBody,
) -> Response[Union[ChangeFinishResponse200, Error]]:
    """Finish a change that waited

     Once its `readyAt` passed, with no passkey: the passkey goes with its sessions, or the code is
    replaced or removed. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        body (ChangeFinishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[ChangeFinishResponse200, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: ChangeFinishBody,
) -> Optional[Union[ChangeFinishResponse200, Error]]:
    """Finish a change that waited

     Once its `readyAt` passed, with no passkey: the passkey goes with its sessions, or the code is
    replaced or removed. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        body (ChangeFinishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[ChangeFinishResponse200, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
