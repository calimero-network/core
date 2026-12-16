from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.recovery_key_body import RecoveryKeyBody
from ...models.recovery_key_set import RecoveryKeySet
from typing import cast


def _get_kwargs(
    org: str,
    *,
    body: RecoveryKeyBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/orgs/{org}/recovery".format(
            org=org,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, RecoveryKeySet]]:
    if response.status_code == 200:
        response_200 = RecoveryKeySet.from_dict(response.json())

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
) -> Response[Union[Error, RecoveryKeySet]]:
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
    body: RecoveryKeyBody,
) -> Response[Union[Error, RecoveryKeySet]]:
    """Set the organization's recovery key

     Set or rotate it (`publicKey`: base64url Ed25519 public key), or remove it (`publicKey: null`; an
    absent `publicKey` removes it too); the owner; cancels a recovery under way. `412` first. An
    organization that owns a deployment keeps its key: removing it is `409 RECOVERY_KEY_REQUIRED` before
    the step-up (rotating stays allowed). From cluster version 1.0.2 rotating or removing a key the
    organization holds waits 72 hours (`pending`, finished with `/orgs/{org}/recovery/rotation/finish`),
    and only then ends a recovery under way; `409 CHANGE_PENDING` while one is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        org (str):
        body (RecoveryKeyBody): The request body of `POST /orgs/{org}/recovery`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, RecoveryKeySet]]
    """

    kwargs = _get_kwargs(
        org=org,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    org: str,
    *,
    client: AuthenticatedClient,
    body: RecoveryKeyBody,
) -> Optional[Union[Error, RecoveryKeySet]]:
    """Set the organization's recovery key

     Set or rotate it (`publicKey`: base64url Ed25519 public key), or remove it (`publicKey: null`; an
    absent `publicKey` removes it too); the owner; cancels a recovery under way. `412` first. An
    organization that owns a deployment keeps its key: removing it is `409 RECOVERY_KEY_REQUIRED` before
    the step-up (rotating stays allowed). From cluster version 1.0.2 rotating or removing a key the
    organization holds waits 72 hours (`pending`, finished with `/orgs/{org}/recovery/rotation/finish`),
    and only then ends a recovery under way; `409 CHANGE_PENDING` while one is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        org (str):
        body (RecoveryKeyBody): The request body of `POST /orgs/{org}/recovery`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, RecoveryKeySet]
    """

    return sync_detailed(
        org=org,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    org: str,
    *,
    client: AuthenticatedClient,
    body: RecoveryKeyBody,
) -> Response[Union[Error, RecoveryKeySet]]:
    """Set the organization's recovery key

     Set or rotate it (`publicKey`: base64url Ed25519 public key), or remove it (`publicKey: null`; an
    absent `publicKey` removes it too); the owner; cancels a recovery under way. `412` first. An
    organization that owns a deployment keeps its key: removing it is `409 RECOVERY_KEY_REQUIRED` before
    the step-up (rotating stays allowed). From cluster version 1.0.2 rotating or removing a key the
    organization holds waits 72 hours (`pending`, finished with `/orgs/{org}/recovery/rotation/finish`),
    and only then ends a recovery under way; `409 CHANGE_PENDING` while one is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        org (str):
        body (RecoveryKeyBody): The request body of `POST /orgs/{org}/recovery`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, RecoveryKeySet]]
    """

    kwargs = _get_kwargs(
        org=org,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    org: str,
    *,
    client: AuthenticatedClient,
    body: RecoveryKeyBody,
) -> Optional[Union[Error, RecoveryKeySet]]:
    """Set the organization's recovery key

     Set or rotate it (`publicKey`: base64url Ed25519 public key), or remove it (`publicKey: null`; an
    absent `publicKey` removes it too); the owner; cancels a recovery under way. `412` first. An
    organization that owns a deployment keeps its key: removing it is `409 RECOVERY_KEY_REQUIRED` before
    the step-up (rotating stays allowed). From cluster version 1.0.2 rotating or removing a key the
    organization holds waits 72 hours (`pending`, finished with `/orgs/{org}/recovery/rotation/finish`),
    and only then ends a recovery under way; `409 CHANGE_PENDING` while one is under way.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        org (str):
        body (RecoveryKeyBody): The request body of `POST /orgs/{org}/recovery`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, RecoveryKeySet]
    """

    return (
        await asyncio_detailed(
            org=org,
            client=client,
            body=body,
        )
    ).parsed
