from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.change_started import ChangeStarted
from ...models.confirm_only import ConfirmOnly
from ...models.error import Error
from typing import cast


def _get_kwargs(
    cred: str,
    *,
    body: ConfirmOnly,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "delete",
        "url": "/auth/passkeys/{cred}".format(
            cred=cred,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[ChangeStarted, Error]]:
    if response.status_code == 200:
        response_200 = ChangeStarted.from_dict(response.json())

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
) -> Response[Union[ChangeStarted, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    cred: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Response[Union[ChangeStarted, Error]]:
    """Remove a passkey

     Its sessions end. `412` first; the retry's JSON body is `{ confirm }`. From cluster version 1.0.2
    the removal waits 24 hours (`pending`), unless a passkey added earlier removes one added within the
    last 24 hours, which goes at once (`{}`); `409 CHANGE_PENDING` while its removal is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        cred (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[ChangeStarted, Error]]
    """

    kwargs = _get_kwargs(
        cred=cred,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    cred: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Optional[Union[ChangeStarted, Error]]:
    """Remove a passkey

     Its sessions end. `412` first; the retry's JSON body is `{ confirm }`. From cluster version 1.0.2
    the removal waits 24 hours (`pending`), unless a passkey added earlier removes one added within the
    last 24 hours, which goes at once (`{}`); `409 CHANGE_PENDING` while its removal is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        cred (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[ChangeStarted, Error]
    """

    return sync_detailed(
        cred=cred,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    cred: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Response[Union[ChangeStarted, Error]]:
    """Remove a passkey

     Its sessions end. `412` first; the retry's JSON body is `{ confirm }`. From cluster version 1.0.2
    the removal waits 24 hours (`pending`), unless a passkey added earlier removes one added within the
    last 24 hours, which goes at once (`{}`); `409 CHANGE_PENDING` while its removal is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        cred (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[ChangeStarted, Error]]
    """

    kwargs = _get_kwargs(
        cred=cred,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    cred: str,
    *,
    client: AuthenticatedClient,
    body: ConfirmOnly,
) -> Optional[Union[ChangeStarted, Error]]:
    """Remove a passkey

     Its sessions end. `412` first; the retry's JSON body is `{ confirm }`. From cluster version 1.0.2
    the removal waits 24 hours (`pending`), unless a passkey added earlier removes one added within the
    last 24 hours, which goes at once (`{}`); `409 CHANGE_PENDING` while its removal is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        cred (str):
        body (ConfirmOnly): The body of a step-up that names nothing else: none (or `{}`) at
            first, the passkey assertion after the `412`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[ChangeStarted, Error]
    """

    return (
        await asyncio_detailed(
            cred=cred,
            client=client,
            body=body,
        )
    ).parsed
