from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.joint_account_made import JointAccountMade
from ...models.joint_create_body import JointCreateBody
from typing import cast


def _get_kwargs(
    *,
    body: JointCreateBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/joint-accounts",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, JointAccountMade]]:
    if response.status_code == 200:
        response_200 = JointAccountMade.from_dict(response.json())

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

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, JointAccountMade]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: JointCreateBody,
) -> Response[Union[Error, JointAccountMade]]:
    """Make a joint account

     An account 2 to 10 accounts hold together (`members`, you among them), which acts only when
    `threshold` of them (all when left out, at least 2) approve the same action, each with their own
    passkey or signing key. Nobody signs in to it, and its members, their keys and its threshold never
    change. It holds and does nothing until every other member accepts it. `412` first. `400 REJECTED`
    where the operator upgrades the cluster's apps; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3. `key` registers a signing key you approve with in place of your passkey, `400 BAD_JOINT_KEY`
    unless it is P-256 or Ed25519 and `proof` is its signature.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        body (JointCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, JointAccountMade]]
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
    body: JointCreateBody,
) -> Optional[Union[Error, JointAccountMade]]:
    """Make a joint account

     An account 2 to 10 accounts hold together (`members`, you among them), which acts only when
    `threshold` of them (all when left out, at least 2) approve the same action, each with their own
    passkey or signing key. Nobody signs in to it, and its members, their keys and its threshold never
    change. It holds and does nothing until every other member accepts it. `412` first. `400 REJECTED`
    where the operator upgrades the cluster's apps; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3. `key` registers a signing key you approve with in place of your passkey, `400 BAD_JOINT_KEY`
    unless it is P-256 or Ed25519 and `proof` is its signature.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        body (JointCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, JointAccountMade]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: JointCreateBody,
) -> Response[Union[Error, JointAccountMade]]:
    """Make a joint account

     An account 2 to 10 accounts hold together (`members`, you among them), which acts only when
    `threshold` of them (all when left out, at least 2) approve the same action, each with their own
    passkey or signing key. Nobody signs in to it, and its members, their keys and its threshold never
    change. It holds and does nothing until every other member accepts it. `412` first. `400 REJECTED`
    where the operator upgrades the cluster's apps; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3. `key` registers a signing key you approve with in place of your passkey, `400 BAD_JOINT_KEY`
    unless it is P-256 or Ed25519 and `proof` is its signature.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        body (JointCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, JointAccountMade]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: JointCreateBody,
) -> Optional[Union[Error, JointAccountMade]]:
    """Make a joint account

     An account 2 to 10 accounts hold together (`members`, you among them), which acts only when
    `threshold` of them (all when left out, at least 2) approve the same action, each with their own
    passkey or signing key. Nobody signs in to it, and its members, their keys and its threshold never
    change. It holds and does nothing until every other member accepts it. `412` first. `400 REJECTED`
    where the operator upgrades the cluster's apps; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3. `key` registers a signing key you approve with in place of your passkey, `400 BAD_JOINT_KEY`
    unless it is P-256 or Ed25519 and `proof` is its signature.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        body (JointCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, JointAccountMade]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
