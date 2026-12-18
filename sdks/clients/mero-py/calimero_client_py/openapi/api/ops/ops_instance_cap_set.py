from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.instance_cap_view import InstanceCapView
from ...models.ops_instance_cap_set_body import OpsInstanceCapSetBody
from typing import cast


def _get_kwargs(
    id: str,
    *,
    body: OpsInstanceCapSetBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/ops/deployments/{id}/instance-cap".format(
            id=id,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, InstanceCapView]]:
    if response.status_code == 200:
        response_200 = InstanceCapView.from_dict(response.json())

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

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 428:
        response_428 = Error.from_dict(response.json())

        return response_428

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, InstanceCapView]]:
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
    body: OpsInstanceCapSetBody,
) -> Response[Union[Error, InstanceCapView]]:
    """Cap the instances made from a deployment

     Sets the whole cap: `total`, the instances made from it that exist at once (the apps a unit creates
    with one not counted), and `perMinute`, the installs the whole cluster admits in one minute of the
    commands' own times; a bound left out is none, and neither removes the cap. Past either, an install
    from it is refused `429 QUOTA_EXCEEDED` before anything is made, judged where root logs the place it
    holds, so two installs racing for the last place make one instance; instances that exist are kept.
    Signed over `cluster / __set_instance_cap / { deployment, cap }`; `404` for no such deployment, `409
    FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (OpsInstanceCapSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, InstanceCapView]]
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
    body: OpsInstanceCapSetBody,
) -> Optional[Union[Error, InstanceCapView]]:
    """Cap the instances made from a deployment

     Sets the whole cap: `total`, the instances made from it that exist at once (the apps a unit creates
    with one not counted), and `perMinute`, the installs the whole cluster admits in one minute of the
    commands' own times; a bound left out is none, and neither removes the cap. Past either, an install
    from it is refused `429 QUOTA_EXCEEDED` before anything is made, judged where root logs the place it
    holds, so two installs racing for the last place make one instance; instances that exist are kept.
    Signed over `cluster / __set_instance_cap / { deployment, cap }`; `404` for no such deployment, `409
    FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (OpsInstanceCapSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, InstanceCapView]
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
    body: OpsInstanceCapSetBody,
) -> Response[Union[Error, InstanceCapView]]:
    """Cap the instances made from a deployment

     Sets the whole cap: `total`, the instances made from it that exist at once (the apps a unit creates
    with one not counted), and `perMinute`, the installs the whole cluster admits in one minute of the
    commands' own times; a bound left out is none, and neither removes the cap. Past either, an install
    from it is refused `429 QUOTA_EXCEEDED` before anything is made, judged where root logs the place it
    holds, so two installs racing for the last place make one instance; instances that exist are kept.
    Signed over `cluster / __set_instance_cap / { deployment, cap }`; `404` for no such deployment, `409
    FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (OpsInstanceCapSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, InstanceCapView]]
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
    body: OpsInstanceCapSetBody,
) -> Optional[Union[Error, InstanceCapView]]:
    """Cap the instances made from a deployment

     Sets the whole cap: `total`, the instances made from it that exist at once (the apps a unit creates
    with one not counted), and `perMinute`, the installs the whole cluster admits in one minute of the
    commands' own times; a bound left out is none, and neither removes the cap. Past either, an install
    from it is refused `429 QUOTA_EXCEEDED` before anything is made, judged where root logs the place it
    holds, so two installs racing for the last place make one instance; instances that exist are kept.
    Signed over `cluster / __set_instance_cap / { deployment, cap }`; `404` for no such deployment, `409
    FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (OpsInstanceCapSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, InstanceCapView]
    """

    return (
        await asyncio_detailed(
            id=id,
            client=client,
            body=body,
        )
    ).parsed
