from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_withdrawn import AppWithdrawn
from ...models.confirm_only import ConfirmOnly
from ...models.error import Error
from typing import cast


def _get_kwargs(
    id: str,
    app: str,
    *,
    body: ConfirmOnly,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "delete",
        "url": "/deployments/{id}/apps/{app}".format(
            id=id,
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppWithdrawn, Error]]:
    if response.status_code == 200:
        response_200 = AppWithdrawn.from_dict(response.json())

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

    if response.status_code == 412:
        response_412 = Error.from_dict(response.json())

        return response_412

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
) -> Response[Union[AppWithdrawn, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    id: str,
    app: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Response[Union[AppWithdrawn, Error]]:
    """Withdraw an offer

     **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        app (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppWithdrawn, Error]]
    """

    kwargs = _get_kwargs(
        id=id,
        app=app,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    id: str,
    app: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Optional[Union[AppWithdrawn, Error]]:
    """Withdraw an offer

     **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        app (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppWithdrawn, Error]
    """

    return sync_detailed(
        id=id,
        app=app,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    id: str,
    app: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Response[Union[AppWithdrawn, Error]]:
    """Withdraw an offer

     **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        app (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppWithdrawn, Error]]
    """

    kwargs = _get_kwargs(
        id=id,
        app=app,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    id: str,
    app: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Optional[Union[AppWithdrawn, Error]]:
    """Withdraw an offer

     **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        app (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppWithdrawn, Error]
    """

    return (
        await asyncio_detailed(
            id=id,
            app=app,
            client=client,
            body=body,
        )
    ).parsed
