from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.org_settings_body import OrgSettingsBody
from ...models.org_settings_set import OrgSettingsSet
from typing import cast


def _get_kwargs(
    org: str,
    *,
    body: OrgSettingsBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/orgs/{org}/settings".format(
            org=org,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, OrgSettingsSet]]:
    if response.status_code == 200:
        response_200 = OrgSettingsSet.from_dict(response.json())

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
) -> Response[Union[Error, OrgSettingsSet]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    org: str,
    *,
    client: AuthenticatedClient,
    body: OrgSettingsBody,
) -> Response[Union[Error, OrgSettingsSet]]:
    """Change the organization's settings

     `allowGuests` (default on): whether its instances take guests, accounts named on one instance (an
    `account` grant) that are not members, where the instance's release allows them too (`guests:
    allowed` in its signed manifest); off, every guest stops reaching its instances at their next
    request. `allowPublicLinks` (default on): whether its instances' public links admit visitors; off,
    creating one is refused and existing ones admit nobody at the visitor's next call. `allowEmbedding`
    (default on): whether other websites may frame its instances' pages, where the instance's release
    marks them and its owner named the websites (`PUT /apps/{app}/embed-sites`); off, every page is
    served with `frame-ancestors 'self'` from the next request; it needs a cluster version that brings
    `embedSites` (`409 FEATURE_NOT_ACTIVE`, before the step-up). A setting left out is kept; none is
    `400`. The owner or an admin; `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (OrgSettingsBody): The request body of `POST /orgs/{org}/settings`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OrgSettingsSet]]
    """

    kwargs = _get_kwargs(
        org=org,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    org: str,
    *,
    client: AuthenticatedClient,
    body: OrgSettingsBody,
) -> Optional[Union[Error, OrgSettingsSet]]:
    """Change the organization's settings

     `allowGuests` (default on): whether its instances take guests, accounts named on one instance (an
    `account` grant) that are not members, where the instance's release allows them too (`guests:
    allowed` in its signed manifest); off, every guest stops reaching its instances at their next
    request. `allowPublicLinks` (default on): whether its instances' public links admit visitors; off,
    creating one is refused and existing ones admit nobody at the visitor's next call. `allowEmbedding`
    (default on): whether other websites may frame its instances' pages, where the instance's release
    marks them and its owner named the websites (`PUT /apps/{app}/embed-sites`); off, every page is
    served with `frame-ancestors 'self'` from the next request; it needs a cluster version that brings
    `embedSites` (`409 FEATURE_NOT_ACTIVE`, before the step-up). A setting left out is kept; none is
    `400`. The owner or an admin; `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (OrgSettingsBody): The request body of `POST /orgs/{org}/settings`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OrgSettingsSet]
    """

    return sync_detailed(
        org=org,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    org: str,
    *,
    client: AuthenticatedClient,
    body: OrgSettingsBody,
) -> Response[Union[Error, OrgSettingsSet]]:
    """Change the organization's settings

     `allowGuests` (default on): whether its instances take guests, accounts named on one instance (an
    `account` grant) that are not members, where the instance's release allows them too (`guests:
    allowed` in its signed manifest); off, every guest stops reaching its instances at their next
    request. `allowPublicLinks` (default on): whether its instances' public links admit visitors; off,
    creating one is refused and existing ones admit nobody at the visitor's next call. `allowEmbedding`
    (default on): whether other websites may frame its instances' pages, where the instance's release
    marks them and its owner named the websites (`PUT /apps/{app}/embed-sites`); off, every page is
    served with `frame-ancestors 'self'` from the next request; it needs a cluster version that brings
    `embedSites` (`409 FEATURE_NOT_ACTIVE`, before the step-up). A setting left out is kept; none is
    `400`. The owner or an admin; `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (OrgSettingsBody): The request body of `POST /orgs/{org}/settings`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OrgSettingsSet]]
    """

    kwargs = _get_kwargs(
        org=org,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    org: str,
    *,
    client: AuthenticatedClient,
    body: OrgSettingsBody,
) -> Optional[Union[Error, OrgSettingsSet]]:
    """Change the organization's settings

     `allowGuests` (default on): whether its instances take guests, accounts named on one instance (an
    `account` grant) that are not members, where the instance's release allows them too (`guests:
    allowed` in its signed manifest); off, every guest stops reaching its instances at their next
    request. `allowPublicLinks` (default on): whether its instances' public links admit visitors; off,
    creating one is refused and existing ones admit nobody at the visitor's next call. `allowEmbedding`
    (default on): whether other websites may frame its instances' pages, where the instance's release
    marks them and its owner named the websites (`PUT /apps/{app}/embed-sites`); off, every page is
    served with `frame-ancestors 'self'` from the next request; it needs a cluster version that brings
    `embedSites` (`409 FEATURE_NOT_ACTIVE`, before the step-up). A setting left out is kept; none is
    `400`. The owner or an admin; `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (OrgSettingsBody): The request body of `POST /orgs/{org}/settings`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OrgSettingsSet]
    """

    return (
        await asyncio_detailed(
            org=org,
            client=client,
            body=body,
        )
    ).parsed
