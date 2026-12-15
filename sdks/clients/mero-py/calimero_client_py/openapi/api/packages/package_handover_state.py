from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.package_handover import PackageHandover
from typing import cast


def _get_kwargs(
    package: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/packages/{package}/handover".format(
            package=package,
        ),
    }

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

    if response.status_code == 404:
        response_404 = Error.from_dict(response.json())

        return response_404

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
) -> Response[Union[Error, PackageHandover]]:
    """Who signs a package and what its next handover signs

     For anyone who sees the package: the cluster's name, the package's current signing key (`did:key`)
    and the handover generation. The current key signs `calimero-package-handover/v1`, the cluster, the
    package, the current key, the new key, the generation and the organization the old key is bound to
    (`org`, shown to that organization's members; empty when unbound), each on its own line.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PackageHandover]]
    """

    kwargs = _get_kwargs(
        package=package,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    package: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, PackageHandover]]:
    """Who signs a package and what its next handover signs

     For anyone who sees the package: the cluster's name, the package's current signing key (`did:key`)
    and the handover generation. The current key signs `calimero-package-handover/v1`, the cluster, the
    package, the current key, the new key, the generation and the organization the old key is bound to
    (`org`, shown to that organization's members; empty when unbound), each on its own line.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PackageHandover]
    """

    return sync_detailed(
        package=package,
        client=client,
    ).parsed


async def asyncio_detailed(
    package: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, PackageHandover]]:
    """Who signs a package and what its next handover signs

     For anyone who sees the package: the cluster's name, the package's current signing key (`did:key`)
    and the handover generation. The current key signs `calimero-package-handover/v1`, the cluster, the
    package, the current key, the new key, the generation and the organization the old key is bound to
    (`org`, shown to that organization's members; empty when unbound), each on its own line.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PackageHandover]]
    """

    kwargs = _get_kwargs(
        package=package,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    package: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, PackageHandover]]:
    """Who signs a package and what its next handover signs

     For anyone who sees the package: the cluster's name, the package's current signing key (`did:key`)
    and the handover generation. The current key signs `calimero-package-handover/v1`, the cluster, the
    package, the current key, the new key, the generation and the organization the old key is bound to
    (`org`, shown to that organization's members; empty when unbound), each on its own line.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):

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
        )
    ).parsed
