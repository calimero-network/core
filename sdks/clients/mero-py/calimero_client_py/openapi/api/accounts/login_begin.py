from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.login_begin_body import LoginBeginBody
from ...models.passkey_challenge import PasskeyChallenge
from typing import cast


def _get_kwargs(
    *,
    body: LoginBeginBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/auth/passkey/login/begin",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PasskeyChallenge]]:
    if response.status_code == 200:
        response_200 = PasskeyChallenge.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PasskeyChallenge]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: Union[AuthenticatedClient, Client],
    body: LoginBeginBody,
) -> Response[Union[Error, PasskeyChallenge]]:
    """Start a sign-in

     A WebAuthn challenge for any passkey of the cluster. `origin` is an app frontend's registered
    origin, whose rp-id the ceremony then uses. `holderKey` (base64url of an uncompressed P-256 public
    point, a browser's non-extractable key) binds the session to that key: the challenge states it, its
    refresh token is used only with the key's `holderProof` and lives 7 days rather than 30. `opens`
    (with `holderKey` only, at most 32) names the packages that session may open in the same browser
    without the passkey again (`POST /account/requests/{request}/open`): the challenge states them.
    `then` names outbound approvals the same passkey makes with the sign-in (in `org`, or in a new
    organization `newOrg` the sign-in creates): the challenge states them, the ceremony asks for a
    verified user, and each runs once the session opens. `options` are the WebAuthn options to hand to
    the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (LoginBeginBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PasskeyChallenge]]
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
    client: Union[AuthenticatedClient, Client],
    body: LoginBeginBody,
) -> Optional[Union[Error, PasskeyChallenge]]:
    """Start a sign-in

     A WebAuthn challenge for any passkey of the cluster. `origin` is an app frontend's registered
    origin, whose rp-id the ceremony then uses. `holderKey` (base64url of an uncompressed P-256 public
    point, a browser's non-extractable key) binds the session to that key: the challenge states it, its
    refresh token is used only with the key's `holderProof` and lives 7 days rather than 30. `opens`
    (with `holderKey` only, at most 32) names the packages that session may open in the same browser
    without the passkey again (`POST /account/requests/{request}/open`): the challenge states them.
    `then` names outbound approvals the same passkey makes with the sign-in (in `org`, or in a new
    organization `newOrg` the sign-in creates): the challenge states them, the ceremony asks for a
    verified user, and each runs once the session opens. `options` are the WebAuthn options to hand to
    the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (LoginBeginBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PasskeyChallenge]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: Union[AuthenticatedClient, Client],
    body: LoginBeginBody,
) -> Response[Union[Error, PasskeyChallenge]]:
    """Start a sign-in

     A WebAuthn challenge for any passkey of the cluster. `origin` is an app frontend's registered
    origin, whose rp-id the ceremony then uses. `holderKey` (base64url of an uncompressed P-256 public
    point, a browser's non-extractable key) binds the session to that key: the challenge states it, its
    refresh token is used only with the key's `holderProof` and lives 7 days rather than 30. `opens`
    (with `holderKey` only, at most 32) names the packages that session may open in the same browser
    without the passkey again (`POST /account/requests/{request}/open`): the challenge states them.
    `then` names outbound approvals the same passkey makes with the sign-in (in `org`, or in a new
    organization `newOrg` the sign-in creates): the challenge states them, the ceremony asks for a
    verified user, and each runs once the session opens. `options` are the WebAuthn options to hand to
    the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (LoginBeginBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PasskeyChallenge]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: Union[AuthenticatedClient, Client],
    body: LoginBeginBody,
) -> Optional[Union[Error, PasskeyChallenge]]:
    """Start a sign-in

     A WebAuthn challenge for any passkey of the cluster. `origin` is an app frontend's registered
    origin, whose rp-id the ceremony then uses. `holderKey` (base64url of an uncompressed P-256 public
    point, a browser's non-extractable key) binds the session to that key: the challenge states it, its
    refresh token is used only with the key's `holderProof` and lives 7 days rather than 30. `opens`
    (with `holderKey` only, at most 32) names the packages that session may open in the same browser
    without the passkey again (`POST /account/requests/{request}/open`): the challenge states them.
    `then` names outbound approvals the same passkey makes with the sign-in (in `org`, or in a new
    organization `newOrg` the sign-in creates): the challenge states them, the ceremony asks for a
    verified user, and each runs once the session opens. `options` are the WebAuthn options to hand to
    the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (LoginBeginBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PasskeyChallenge]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
