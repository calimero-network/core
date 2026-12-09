from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.package_install_body import PackageInstallBody
from ...models.package_installed import PackageInstalled
from typing import cast


def _get_kwargs(
    *,
    body: PackageInstallBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/packages/install",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PackageInstalled]]:
    if response.status_code == 200:
        response_200 = PackageInstalled.from_dict(response.json())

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

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 422:
        response_422 = Error.from_dict(response.json())

        return response_422

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PackageInstalled]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: PackageInstallBody,
) -> Response[Union[Error, PackageInstalled]]:
    """Install a release from the registry

     For the organization `org` names (the caller a member, else `404`), else the caller's only one (`400
    ORG_REQUIRED` in several). A release the registry serves without its credential is public: everyone
    here uses it. Else it is fetched with the credential and the caller's account, and is private: only
    the members of the organizations it was installed for use it, and an install for another adds that
    one; installed for none (the caller is in none), only the accounts that install it use it. `404`
    when the registry serves it to neither; `403 ACCOUNT_NOT_LINKED` when the registry refuses the
    caller's account as linked to no Calimero Cloud developer (link it in Calimero Cloud, under node
    accounts).

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (PackageInstallBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PackageInstalled]]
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
    body: PackageInstallBody,
) -> Optional[Union[Error, PackageInstalled]]:
    """Install a release from the registry

     For the organization `org` names (the caller a member, else `404`), else the caller's only one (`400
    ORG_REQUIRED` in several). A release the registry serves without its credential is public: everyone
    here uses it. Else it is fetched with the credential and the caller's account, and is private: only
    the members of the organizations it was installed for use it, and an install for another adds that
    one; installed for none (the caller is in none), only the accounts that install it use it. `404`
    when the registry serves it to neither; `403 ACCOUNT_NOT_LINKED` when the registry refuses the
    caller's account as linked to no Calimero Cloud developer (link it in Calimero Cloud, under node
    accounts).

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (PackageInstallBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PackageInstalled]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: PackageInstallBody,
) -> Response[Union[Error, PackageInstalled]]:
    """Install a release from the registry

     For the organization `org` names (the caller a member, else `404`), else the caller's only one (`400
    ORG_REQUIRED` in several). A release the registry serves without its credential is public: everyone
    here uses it. Else it is fetched with the credential and the caller's account, and is private: only
    the members of the organizations it was installed for use it, and an install for another adds that
    one; installed for none (the caller is in none), only the accounts that install it use it. `404`
    when the registry serves it to neither; `403 ACCOUNT_NOT_LINKED` when the registry refuses the
    caller's account as linked to no Calimero Cloud developer (link it in Calimero Cloud, under node
    accounts).

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (PackageInstallBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PackageInstalled]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: PackageInstallBody,
) -> Optional[Union[Error, PackageInstalled]]:
    """Install a release from the registry

     For the organization `org` names (the caller a member, else `404`), else the caller's only one (`400
    ORG_REQUIRED` in several). A release the registry serves without its credential is public: everyone
    here uses it. Else it is fetched with the credential and the caller's account, and is private: only
    the members of the organizations it was installed for use it, and an install for another adds that
    one; installed for none (the caller is in none), only the accounts that install it use it. `404`
    when the registry serves it to neither; `403 ACCOUNT_NOT_LINKED` when the registry refuses the
    caller's account as linked to no Calimero Cloud developer (link it in Calimero Cloud, under node
    accounts).

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (PackageInstallBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PackageInstalled]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
