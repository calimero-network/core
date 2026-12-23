from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.joint_approvals import JointApprovals
from ...models.joint_approve_body import JointApproveBody
from typing import cast


def _get_kwargs(
    account: str,
    *,
    body: JointApproveBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/joint-accounts/{account}/approve".format(
            account=account,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, JointApprovals]]:
    if response.status_code == 200:
        response_200 = JointApprovals.from_dict(response.json())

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
) -> Response[Union[Error, JointApprovals]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    account: str,
    *,
    client: AuthenticatedClient,
    body: JointApproveBody,
) -> Response[Union[Error, JointApprovals]]:
    """Approve a waiting action

     As a member of the joint account, the action `GET /joint-accounts` lists with this `id`: with a
    passkey (`412` first), or with the member's signing key (`409 JOINT_SIGNATURE_REQUIRED` names the
    statement to sign; the retry carries `jointSignature`). It records the approval and carries nothing
    out: once `needed` is 0, the request that proposed the action goes through when a member sends it
    again. `404` when the action was done or expired.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        account (str):
        body (JointApproveBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, JointApprovals]]
    """

    kwargs = _get_kwargs(
        account=account,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    account: str,
    *,
    client: AuthenticatedClient,
    body: JointApproveBody,
) -> Optional[Union[Error, JointApprovals]]:
    """Approve a waiting action

     As a member of the joint account, the action `GET /joint-accounts` lists with this `id`: with a
    passkey (`412` first), or with the member's signing key (`409 JOINT_SIGNATURE_REQUIRED` names the
    statement to sign; the retry carries `jointSignature`). It records the approval and carries nothing
    out: once `needed` is 0, the request that proposed the action goes through when a member sends it
    again. `404` when the action was done or expired.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        account (str):
        body (JointApproveBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, JointApprovals]
    """

    return sync_detailed(
        account=account,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    account: str,
    *,
    client: AuthenticatedClient,
    body: JointApproveBody,
) -> Response[Union[Error, JointApprovals]]:
    """Approve a waiting action

     As a member of the joint account, the action `GET /joint-accounts` lists with this `id`: with a
    passkey (`412` first), or with the member's signing key (`409 JOINT_SIGNATURE_REQUIRED` names the
    statement to sign; the retry carries `jointSignature`). It records the approval and carries nothing
    out: once `needed` is 0, the request that proposed the action goes through when a member sends it
    again. `404` when the action was done or expired.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        account (str):
        body (JointApproveBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, JointApprovals]]
    """

    kwargs = _get_kwargs(
        account=account,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    account: str,
    *,
    client: AuthenticatedClient,
    body: JointApproveBody,
) -> Optional[Union[Error, JointApprovals]]:
    """Approve a waiting action

     As a member of the joint account, the action `GET /joint-accounts` lists with this `id`: with a
    passkey (`412` first), or with the member's signing key (`409 JOINT_SIGNATURE_REQUIRED` names the
    statement to sign; the retry carries `jointSignature`). It records the approval and carries nothing
    out: once `needed` is 0, the request that proposed the action goes through when a member sends it
    again. `404` when the action was done or expired.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        account (str):
        body (JointApproveBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, JointApprovals]
    """

    return (
        await asyncio_detailed(
            account=account,
            client=client,
            body=body,
        )
    ).parsed
