from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.handover_body import HandoverBody
from ...models.package_handover import PackageHandover
from typing import cast


def _get_kwargs(
    package: str,
    *,
    body: HandoverBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/packages/{package}/handover".format(
            package=package,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PackageHandover]]:
    if response.status_code == 200:
        response_200 = PackageHandover.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PackageHandover]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    package: str,
    *,
    client: AuthenticatedClient,
    body: HandoverBody,
) -> Response[Union[Error, PackageHandover]]:
    """Hand a package to a new signing key

     The current signing key's Ed25519 signature over the handover statement (`GET
    /packages/{package}/handover` has the generation) and the new key's (`toPublicKey`, `toSignature`:
    it holds the key it takes), carried by anyone who may install packages, or by an `APPROVE_RELEASES`
    holder of the organization that governs the package when one does (refused otherwise, like binding a
    key). Afterwards releases signed by `to` are accepted and the old key's are not, and the package's
    pinned instances keep taking its updates (crossing from the old key's releases to the new key's is
    red and needs the owner). Refused `403` unless the current key signed it, `409` when it names the
    current key, a key that is not a `did:key`, or the development key. The old key's organization keeps
    governing the package until it binds the new key, and no other organization may, whatever the old
    key is bound to later; refused `409` for a key bound to an organization other than the one governing
    the package (an ungoverned package included) and for a package the operator manages. A package takes
    any number of handovers. `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.2.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        body (HandoverBody): The request body of `POST /packages/{package}/handover`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PackageHandover]]
    """

    kwargs = _get_kwargs(
        package=package,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    package: str,
    *,
    client: AuthenticatedClient,
    body: HandoverBody,
) -> Optional[Union[Error, PackageHandover]]:
    """Hand a package to a new signing key

     The current signing key's Ed25519 signature over the handover statement (`GET
    /packages/{package}/handover` has the generation) and the new key's (`toPublicKey`, `toSignature`:
    it holds the key it takes), carried by anyone who may install packages, or by an `APPROVE_RELEASES`
    holder of the organization that governs the package when one does (refused otherwise, like binding a
    key). Afterwards releases signed by `to` are accepted and the old key's are not, and the package's
    pinned instances keep taking its updates (crossing from the old key's releases to the new key's is
    red and needs the owner). Refused `403` unless the current key signed it, `409` when it names the
    current key, a key that is not a `did:key`, or the development key. The old key's organization keeps
    governing the package until it binds the new key, and no other organization may, whatever the old
    key is bound to later; refused `409` for a key bound to an organization other than the one governing
    the package (an ungoverned package included) and for a package the operator manages. A package takes
    any number of handovers. `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.2.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        body (HandoverBody): The request body of `POST /packages/{package}/handover`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PackageHandover]
    """

    return sync_detailed(
        package=package,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    package: str,
    *,
    client: AuthenticatedClient,
    body: HandoverBody,
) -> Response[Union[Error, PackageHandover]]:
    """Hand a package to a new signing key

     The current signing key's Ed25519 signature over the handover statement (`GET
    /packages/{package}/handover` has the generation) and the new key's (`toPublicKey`, `toSignature`:
    it holds the key it takes), carried by anyone who may install packages, or by an `APPROVE_RELEASES`
    holder of the organization that governs the package when one does (refused otherwise, like binding a
    key). Afterwards releases signed by `to` are accepted and the old key's are not, and the package's
    pinned instances keep taking its updates (crossing from the old key's releases to the new key's is
    red and needs the owner). Refused `403` unless the current key signed it, `409` when it names the
    current key, a key that is not a `did:key`, or the development key. The old key's organization keeps
    governing the package until it binds the new key, and no other organization may, whatever the old
    key is bound to later; refused `409` for a key bound to an organization other than the one governing
    the package (an ungoverned package included) and for a package the operator manages. A package takes
    any number of handovers. `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.2.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        body (HandoverBody): The request body of `POST /packages/{package}/handover`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PackageHandover]]
    """

    kwargs = _get_kwargs(
        package=package,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    package: str,
    *,
    client: AuthenticatedClient,
    body: HandoverBody,
) -> Optional[Union[Error, PackageHandover]]:
    """Hand a package to a new signing key

     The current signing key's Ed25519 signature over the handover statement (`GET
    /packages/{package}/handover` has the generation) and the new key's (`toPublicKey`, `toSignature`:
    it holds the key it takes), carried by anyone who may install packages, or by an `APPROVE_RELEASES`
    holder of the organization that governs the package when one does (refused otherwise, like binding a
    key). Afterwards releases signed by `to` are accepted and the old key's are not, and the package's
    pinned instances keep taking its updates (crossing from the old key's releases to the new key's is
    red and needs the owner). Refused `403` unless the current key signed it, `409` when it names the
    current key, a key that is not a `did:key`, or the development key. The old key's organization keeps
    governing the package until it binds the new key, and no other organization may, whatever the old
    key is bound to later; refused `409` for a key bound to an organization other than the one governing
    the package (an ungoverned package included) and for a package the operator manages. A package takes
    any number of handovers. `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.2.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        body (HandoverBody): The request body of `POST /packages/{package}/handover`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PackageHandover]
    """

    return (
        await asyncio_detailed(
            package=package,
            client=client,
            body=body,
        )
    ).parsed
