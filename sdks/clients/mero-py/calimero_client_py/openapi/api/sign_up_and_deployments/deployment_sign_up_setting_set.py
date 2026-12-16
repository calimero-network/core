from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.deployment_sign_up_body import DeploymentSignUpBody
from ...models.deployment_sign_up_set import DeploymentSignUpSet
from ...models.error import Error
from typing import cast


def _get_kwargs(
    id: str,
    *,
    body: DeploymentSignUpBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/deployments/{id}/sign-up".format(
            id=id,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[DeploymentSignUpSet, Error]]:
    if response.status_code == 200:
        response_200 = DeploymentSignUpSet.from_dict(response.json())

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
) -> Response[Union[DeploymentSignUpSet, Error]]:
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
    body: DeploymentSignUpBody,
) -> Response[Union[DeploymentSignUpSet, Error]]:
    """Set who may sign up through a deployment

     A manager of the deployment, with a step-up over `deployment:{id} / __set_sign_up / { signUp }` (the
    whole setting): its policy (`open`, `gated` or `none`), the accounts a minute it takes on each node
    (`perMinute`, 1 to 600, default 10) and in all (`total`, at least 1, default 10,000). Judged where
    each sign-up through it without an invite applies (`register/begin { deployment }`), so a leader
    cannot let anyone else in; until it is set, the deployment takes no sign-ups under the cluster's
    `deployments` policy. The accounts made through it so far still count against a new total. `400
    REJECTED` out of bounds; `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentSignUpBody): The request body of `PUT /deployments/{id}/sign-up`:
            `perMinute` and `total` are their defaults (10 and 10,000) when left out.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[DeploymentSignUpSet, Error]]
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
    body: DeploymentSignUpBody,
) -> Optional[Union[DeploymentSignUpSet, Error]]:
    """Set who may sign up through a deployment

     A manager of the deployment, with a step-up over `deployment:{id} / __set_sign_up / { signUp }` (the
    whole setting): its policy (`open`, `gated` or `none`), the accounts a minute it takes on each node
    (`perMinute`, 1 to 600, default 10) and in all (`total`, at least 1, default 10,000). Judged where
    each sign-up through it without an invite applies (`register/begin { deployment }`), so a leader
    cannot let anyone else in; until it is set, the deployment takes no sign-ups under the cluster's
    `deployments` policy. The accounts made through it so far still count against a new total. `400
    REJECTED` out of bounds; `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentSignUpBody): The request body of `PUT /deployments/{id}/sign-up`:
            `perMinute` and `total` are their defaults (10 and 10,000) when left out.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[DeploymentSignUpSet, Error]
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
    body: DeploymentSignUpBody,
) -> Response[Union[DeploymentSignUpSet, Error]]:
    """Set who may sign up through a deployment

     A manager of the deployment, with a step-up over `deployment:{id} / __set_sign_up / { signUp }` (the
    whole setting): its policy (`open`, `gated` or `none`), the accounts a minute it takes on each node
    (`perMinute`, 1 to 600, default 10) and in all (`total`, at least 1, default 10,000). Judged where
    each sign-up through it without an invite applies (`register/begin { deployment }`), so a leader
    cannot let anyone else in; until it is set, the deployment takes no sign-ups under the cluster's
    `deployments` policy. The accounts made through it so far still count against a new total. `400
    REJECTED` out of bounds; `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentSignUpBody): The request body of `PUT /deployments/{id}/sign-up`:
            `perMinute` and `total` are their defaults (10 and 10,000) when left out.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[DeploymentSignUpSet, Error]]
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
    body: DeploymentSignUpBody,
) -> Optional[Union[DeploymentSignUpSet, Error]]:
    """Set who may sign up through a deployment

     A manager of the deployment, with a step-up over `deployment:{id} / __set_sign_up / { signUp }` (the
    whole setting): its policy (`open`, `gated` or `none`), the accounts a minute it takes on each node
    (`perMinute`, 1 to 600, default 10) and in all (`total`, at least 1, default 10,000). Judged where
    each sign-up through it without an invite applies (`register/begin { deployment }`), so a leader
    cannot let anyone else in; until it is set, the deployment takes no sign-ups under the cluster's
    `deployments` policy. The accounts made through it so far still count against a new total. `400
    REJECTED` out of bounds; `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        id (str):
        body (DeploymentSignUpBody): The request body of `PUT /deployments/{id}/sign-up`:
            `perMinute` and `total` are their defaults (10 and 10,000) when left out.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[DeploymentSignUpSet, Error]
    """

    return (
        await asyncio_detailed(
            id=id,
            client=client,
            body=body,
        )
    ).parsed
