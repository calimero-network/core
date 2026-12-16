from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.gate_key_body import GateKeyBody
from ...models.gate_keys import GateKeys
from typing import cast


def _get_kwargs(
    id: str,
    *,
    body: GateKeyBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/deployments/{id}/gate-keys".format(
            id=id,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, GateKeys]]:
    if response.status_code == 200:
        response_200 = GateKeys.from_dict(response.json())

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

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, GateKeys]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    id: str,
    *,
    client: AuthenticatedClient,
    body: GateKeyBody,
) -> Response[Union[Error, GateKeys]]:
    """Register a gate key on a deployment

     A gate is a service that checks a condition (a captcha, an email code) and signs an admission bound
    to the new passkey's public key (`GateAdmission`); the node checks only that signature. A manager of
    the deployment, with a step-up over `deployment:{id} / __add_gate_key / { key, label }`. `400
    REJECTED` for a key that is not 32 bytes of base64url, a name past 64 characters, or a key
    registered already; at most 8 per deployment (`429 QUOTA_EXCEEDED`); `409 FEATURE_NOT_ACTIVE` below
    the cluster version that brings admissions.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (GateKeyBody): The request body of `POST /deployments/{id}/gate-keys`: the gate's
            Ed25519 public key (32 bytes, base64url) and a name for it (at most 64 characters, empty
            when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, GateKeys]]
    """

    kwargs = _get_kwargs(
        id=id,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    id: str,
    *,
    client: AuthenticatedClient,
    body: GateKeyBody,
) -> Optional[Union[Error, GateKeys]]:
    """Register a gate key on a deployment

     A gate is a service that checks a condition (a captcha, an email code) and signs an admission bound
    to the new passkey's public key (`GateAdmission`); the node checks only that signature. A manager of
    the deployment, with a step-up over `deployment:{id} / __add_gate_key / { key, label }`. `400
    REJECTED` for a key that is not 32 bytes of base64url, a name past 64 characters, or a key
    registered already; at most 8 per deployment (`429 QUOTA_EXCEEDED`); `409 FEATURE_NOT_ACTIVE` below
    the cluster version that brings admissions.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (GateKeyBody): The request body of `POST /deployments/{id}/gate-keys`: the gate's
            Ed25519 public key (32 bytes, base64url) and a name for it (at most 64 characters, empty
            when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, GateKeys]
    """

    return sync_detailed(
        id=id,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    id: str,
    *,
    client: AuthenticatedClient,
    body: GateKeyBody,
) -> Response[Union[Error, GateKeys]]:
    """Register a gate key on a deployment

     A gate is a service that checks a condition (a captcha, an email code) and signs an admission bound
    to the new passkey's public key (`GateAdmission`); the node checks only that signature. A manager of
    the deployment, with a step-up over `deployment:{id} / __add_gate_key / { key, label }`. `400
    REJECTED` for a key that is not 32 bytes of base64url, a name past 64 characters, or a key
    registered already; at most 8 per deployment (`429 QUOTA_EXCEEDED`); `409 FEATURE_NOT_ACTIVE` below
    the cluster version that brings admissions.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (GateKeyBody): The request body of `POST /deployments/{id}/gate-keys`: the gate's
            Ed25519 public key (32 bytes, base64url) and a name for it (at most 64 characters, empty
            when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, GateKeys]]
    """

    kwargs = _get_kwargs(
        id=id,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    id: str,
    *,
    client: AuthenticatedClient,
    body: GateKeyBody,
) -> Optional[Union[Error, GateKeys]]:
    """Register a gate key on a deployment

     A gate is a service that checks a condition (a captcha, an email code) and signs an admission bound
    to the new passkey's public key (`GateAdmission`); the node checks only that signature. A manager of
    the deployment, with a step-up over `deployment:{id} / __add_gate_key / { key, label }`. `400
    REJECTED` for a key that is not 32 bytes of base64url, a name past 64 characters, or a key
    registered already; at most 8 per deployment (`429 QUOTA_EXCEEDED`); `409 FEATURE_NOT_ACTIVE` below
    the cluster version that brings admissions.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (GateKeyBody): The request body of `POST /deployments/{id}/gate-keys`: the gate's
            Ed25519 public key (32 bytes, base64url) and a name for it (at most 64 characters, empty
            when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, GateKeys]
    """

    return (
        await asyncio_detailed(
            id=id,
            client=client,
            body=body,
        )
    ).parsed
