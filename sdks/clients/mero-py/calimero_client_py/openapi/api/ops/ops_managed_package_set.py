from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.managed_packages import ManagedPackages
from ...models.ops_managed_package_set_body import OpsManagedPackageSetBody
from typing import cast


def _get_kwargs(
    *,
    body: OpsManagedPackageSetBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/ops/managed-packages",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, ManagedPackages]]:
    if response.status_code == 200:
        response_200 = ManagedPackages.from_dict(response.json())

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
) -> Response[Union[Error, ManagedPackages]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: OpsManagedPackageSetBody,
) -> Response[Union[Error, ManagedPackages]]:
    """Manage a package

     In any governance. While the operator manages a package (installed, and still signed by `signer`),
    only its approval (`POST /ops/outbound`) lets the package's apps call out, in every organization,
    and an organization's approval of it is refused `403 OPERATOR_MANAGED`; an organization's egress
    switch still turns its apps' requests off. `managed: false` stops managing it. Signed over `cluster
    / __manage_package / { package, signer, managed }`; `400 REJECTED` for a package not installed or
    signed by another signer, or past 64 managed packages.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsManagedPackageSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, ManagedPackages]]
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
    body: OpsManagedPackageSetBody,
) -> Optional[Union[Error, ManagedPackages]]:
    """Manage a package

     In any governance. While the operator manages a package (installed, and still signed by `signer`),
    only its approval (`POST /ops/outbound`) lets the package's apps call out, in every organization,
    and an organization's approval of it is refused `403 OPERATOR_MANAGED`; an organization's egress
    switch still turns its apps' requests off. `managed: false` stops managing it. Signed over `cluster
    / __manage_package / { package, signer, managed }`; `400 REJECTED` for a package not installed or
    signed by another signer, or past 64 managed packages.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsManagedPackageSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, ManagedPackages]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: OpsManagedPackageSetBody,
) -> Response[Union[Error, ManagedPackages]]:
    """Manage a package

     In any governance. While the operator manages a package (installed, and still signed by `signer`),
    only its approval (`POST /ops/outbound`) lets the package's apps call out, in every organization,
    and an organization's approval of it is refused `403 OPERATOR_MANAGED`; an organization's egress
    switch still turns its apps' requests off. `managed: false` stops managing it. Signed over `cluster
    / __manage_package / { package, signer, managed }`; `400 REJECTED` for a package not installed or
    signed by another signer, or past 64 managed packages.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsManagedPackageSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, ManagedPackages]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: OpsManagedPackageSetBody,
) -> Optional[Union[Error, ManagedPackages]]:
    """Manage a package

     In any governance. While the operator manages a package (installed, and still signed by `signer`),
    only its approval (`POST /ops/outbound`) lets the package's apps call out, in every organization,
    and an organization's approval of it is refused `403 OPERATOR_MANAGED`; an organization's egress
    switch still turns its apps' requests off. `managed: false` stops managing it. Signed over `cluster
    / __manage_package / { package, signer, managed }`; `400 REJECTED` for a package not installed or
    signed by another signer, or past 64 managed packages.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsManagedPackageSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, ManagedPackages]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
