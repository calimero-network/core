from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.deployment_gate_body import DeploymentGateBody
from ...models.deployment_gate_set import DeploymentGateSet
from ...models.error import Error
from typing import cast


def _get_kwargs(
    id: str,
    *,
    body: DeploymentGateBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/deployments/{id}/gate".format(
            id=id,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[DeploymentGateSet, Error]]:
    if response.status_code == 200:
        response_200 = DeploymentGateSet.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[DeploymentGateSet, Error]]:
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
    body: DeploymentGateBody,
) -> Response[Union[DeploymentGateSet, Error]]:
    r"""Name a deployment's sign-up gate

     A sign-up through the deployment on the node's account page goes to the gate first, before any
    passkey is made: the page sends the person to `url` with `request`, `deployment` and `return` (the
    page) added, and goes on only with the gate's Ed25519 signature over `calimero.admission.v1\0 ||
    deployment || 0 || request || 0 || expiresAt` (decimal Unix seconds, at most 15 minutes ahead),
    checked against `key`. `gate: null` drops it. A manager, with a step-up over `deployment:{id} /
    __set_gate / { gate }`; `400 REJECTED` for a URL that is not https (http on a localhost name),
    carries a fragment or is past 512 bytes, or a key that is not 32 bytes; `404` dropping a gate the
    deployment does not name.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentGateBody): The request body of `PUT /deployments/{id}/gate`: the sign-up
            gate to name, or `null` to drop it.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[DeploymentGateSet, Error]]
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
    body: DeploymentGateBody,
) -> Optional[Union[DeploymentGateSet, Error]]:
    r"""Name a deployment's sign-up gate

     A sign-up through the deployment on the node's account page goes to the gate first, before any
    passkey is made: the page sends the person to `url` with `request`, `deployment` and `return` (the
    page) added, and goes on only with the gate's Ed25519 signature over `calimero.admission.v1\0 ||
    deployment || 0 || request || 0 || expiresAt` (decimal Unix seconds, at most 15 minutes ahead),
    checked against `key`. `gate: null` drops it. A manager, with a step-up over `deployment:{id} /
    __set_gate / { gate }`; `400 REJECTED` for a URL that is not https (http on a localhost name),
    carries a fragment or is past 512 bytes, or a key that is not 32 bytes; `404` dropping a gate the
    deployment does not name.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentGateBody): The request body of `PUT /deployments/{id}/gate`: the sign-up
            gate to name, or `null` to drop it.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[DeploymentGateSet, Error]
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
    body: DeploymentGateBody,
) -> Response[Union[DeploymentGateSet, Error]]:
    r"""Name a deployment's sign-up gate

     A sign-up through the deployment on the node's account page goes to the gate first, before any
    passkey is made: the page sends the person to `url` with `request`, `deployment` and `return` (the
    page) added, and goes on only with the gate's Ed25519 signature over `calimero.admission.v1\0 ||
    deployment || 0 || request || 0 || expiresAt` (decimal Unix seconds, at most 15 minutes ahead),
    checked against `key`. `gate: null` drops it. A manager, with a step-up over `deployment:{id} /
    __set_gate / { gate }`; `400 REJECTED` for a URL that is not https (http on a localhost name),
    carries a fragment or is past 512 bytes, or a key that is not 32 bytes; `404` dropping a gate the
    deployment does not name.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentGateBody): The request body of `PUT /deployments/{id}/gate`: the sign-up
            gate to name, or `null` to drop it.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[DeploymentGateSet, Error]]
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
    body: DeploymentGateBody,
) -> Optional[Union[DeploymentGateSet, Error]]:
    r"""Name a deployment's sign-up gate

     A sign-up through the deployment on the node's account page goes to the gate first, before any
    passkey is made: the page sends the person to `url` with `request`, `deployment` and `return` (the
    page) added, and goes on only with the gate's Ed25519 signature over `calimero.admission.v1\0 ||
    deployment || 0 || request || 0 || expiresAt` (decimal Unix seconds, at most 15 minutes ahead),
    checked against `key`. `gate: null` drops it. A manager, with a step-up over `deployment:{id} /
    __set_gate / { gate }`; `400 REJECTED` for a URL that is not https (http on a localhost name),
    carries a fragment or is past 512 bytes, or a key that is not 32 bytes; `404` dropping a gate the
    deployment does not name.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentGateBody): The request body of `PUT /deployments/{id}/gate`: the sign-up
            gate to name, or `null` to drop it.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[DeploymentGateSet, Error]
    """

    return (
        await asyncio_detailed(
            id=id,
            client=client,
            body=body,
        )
    ).parsed
