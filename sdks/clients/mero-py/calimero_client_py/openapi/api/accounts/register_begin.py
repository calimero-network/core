from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.passkey_challenge import PasskeyChallenge
from ...models.register_begin_body import RegisterBeginBody
from typing import cast


def _get_kwargs(
    *,
    body: RegisterBeginBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/auth/passkey/register/begin",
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

    if response.status_code == 403:
        response_403 = Error.from_dict(response.json())

        return response_403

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
    body: RegisterBeginBody,
) -> Response[Union[Error, PasskeyChallenge]]:
    """Start a sign-up

     Creation options for a new passkey. `invite` is an organization or cluster sign-up invite token,
    which the policy may require; `deployment` the deployment the person signs up through (a frontend on
    its host names it), whose sign-up setting is judged too unless `invite` admits it (an invite admits
    on its own and is not counted against the deployment): `403 SIGN_UP_REFUSED` for one that takes no
    new accounts, does not exist or, under the `deployments` policy, never set its sign-up, `403
    ADMISSION_REQUIRED` for a gated one, `429 QUOTA_EXCEEDED` past its allowance this minute or its
    total, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it. `403 SIGN_UP_REFUSED` when
    the policy would refuse the sign-up (`deployments` without a deployment or an invite); `429
    RATE_LIMITED`, with `Retry-After`, while this node has taken as many sign-ups as it takes per minute
    (the retry of `register/finish` spends one, invited or not). `options` are the WebAuthn options to
    hand to the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (RegisterBeginBody):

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
    body: RegisterBeginBody,
) -> Optional[Union[Error, PasskeyChallenge]]:
    """Start a sign-up

     Creation options for a new passkey. `invite` is an organization or cluster sign-up invite token,
    which the policy may require; `deployment` the deployment the person signs up through (a frontend on
    its host names it), whose sign-up setting is judged too unless `invite` admits it (an invite admits
    on its own and is not counted against the deployment): `403 SIGN_UP_REFUSED` for one that takes no
    new accounts, does not exist or, under the `deployments` policy, never set its sign-up, `403
    ADMISSION_REQUIRED` for a gated one, `429 QUOTA_EXCEEDED` past its allowance this minute or its
    total, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it. `403 SIGN_UP_REFUSED` when
    the policy would refuse the sign-up (`deployments` without a deployment or an invite); `429
    RATE_LIMITED`, with `Retry-After`, while this node has taken as many sign-ups as it takes per minute
    (the retry of `register/finish` spends one, invited or not). `options` are the WebAuthn options to
    hand to the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (RegisterBeginBody):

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
    body: RegisterBeginBody,
) -> Response[Union[Error, PasskeyChallenge]]:
    """Start a sign-up

     Creation options for a new passkey. `invite` is an organization or cluster sign-up invite token,
    which the policy may require; `deployment` the deployment the person signs up through (a frontend on
    its host names it), whose sign-up setting is judged too unless `invite` admits it (an invite admits
    on its own and is not counted against the deployment): `403 SIGN_UP_REFUSED` for one that takes no
    new accounts, does not exist or, under the `deployments` policy, never set its sign-up, `403
    ADMISSION_REQUIRED` for a gated one, `429 QUOTA_EXCEEDED` past its allowance this minute or its
    total, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it. `403 SIGN_UP_REFUSED` when
    the policy would refuse the sign-up (`deployments` without a deployment or an invite); `429
    RATE_LIMITED`, with `Retry-After`, while this node has taken as many sign-ups as it takes per minute
    (the retry of `register/finish` spends one, invited or not). `options` are the WebAuthn options to
    hand to the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (RegisterBeginBody):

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
    body: RegisterBeginBody,
) -> Optional[Union[Error, PasskeyChallenge]]:
    """Start a sign-up

     Creation options for a new passkey. `invite` is an organization or cluster sign-up invite token,
    which the policy may require; `deployment` the deployment the person signs up through (a frontend on
    its host names it), whose sign-up setting is judged too unless `invite` admits it (an invite admits
    on its own and is not counted against the deployment): `403 SIGN_UP_REFUSED` for one that takes no
    new accounts, does not exist or, under the `deployments` policy, never set its sign-up, `403
    ADMISSION_REQUIRED` for a gated one, `429 QUOTA_EXCEEDED` past its allowance this minute or its
    total, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it. `403 SIGN_UP_REFUSED` when
    the policy would refuse the sign-up (`deployments` without a deployment or an invite); `429
    RATE_LIMITED`, with `Retry-After`, while this node has taken as many sign-ups as it takes per minute
    (the retry of `register/finish` spends one, invited or not). `options` are the WebAuthn options to
    hand to the browser as they are: free-form here, their shape is WebAuthn's.

    **Who:** anyone.

    Args:
        body (RegisterBeginBody):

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
