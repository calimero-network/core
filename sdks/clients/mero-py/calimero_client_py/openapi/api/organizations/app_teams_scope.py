from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_teams_scoped import AppTeamsScoped
from ...models.error import Error
from ...models.scope_apps_body import ScopeAppsBody
from typing import cast


def _get_kwargs(
    org: str,
    *,
    body: ScopeAppsBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/orgs/{org}/app-teams".format(
            org=org,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppTeamsScoped, Error]]:
    if response.status_code == 200:
        response_200 = AppTeamsScoped.from_dict(response.json())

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
) -> Response[Union[AppTeamsScoped, Error]]:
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
    body: ScopeAppsBody,
) -> Response[Union[AppTeamsScoped, Error]]:
    """Give apps app teams, or open or close one

     The owner or an admin; `keep` names who stays when a team closes; `childTeams` says whether the app
    team's members make restricted teams below it (private channels), adding or removing
    `CREATE_CHILD_TEAM` (absent: as they are). Naming `join` or `childTeams` on any package leaves
    `shared` unset to mean no other team. `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (ScopeAppsBody): The request body of `POST /orgs/{org}/app-teams`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppTeamsScoped, Error]]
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
    body: ScopeAppsBody,
) -> Optional[Union[AppTeamsScoped, Error]]:
    """Give apps app teams, or open or close one

     The owner or an admin; `keep` names who stays when a team closes; `childTeams` says whether the app
    team's members make restricted teams below it (private channels), adding or removing
    `CREATE_CHILD_TEAM` (absent: as they are). Naming `join` or `childTeams` on any package leaves
    `shared` unset to mean no other team. `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (ScopeAppsBody): The request body of `POST /orgs/{org}/app-teams`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppTeamsScoped, Error]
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
    body: ScopeAppsBody,
) -> Response[Union[AppTeamsScoped, Error]]:
    """Give apps app teams, or open or close one

     The owner or an admin; `keep` names who stays when a team closes; `childTeams` says whether the app
    team's members make restricted teams below it (private channels), adding or removing
    `CREATE_CHILD_TEAM` (absent: as they are). Naming `join` or `childTeams` on any package leaves
    `shared` unset to mean no other team. `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (ScopeAppsBody): The request body of `POST /orgs/{org}/app-teams`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppTeamsScoped, Error]]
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
    body: ScopeAppsBody,
) -> Optional[Union[AppTeamsScoped, Error]]:
    """Give apps app teams, or open or close one

     The owner or an admin; `keep` names who stays when a team closes; `childTeams` says whether the app
    team's members make restricted teams below it (private channels), adding or removing
    `CREATE_CHILD_TEAM` (absent: as they are). Naming `join` or `childTeams` on any package leaves
    `shared` unset to mean no other team. `412` first.

    **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED`
    first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        org (str):
        body (ScopeAppsBody): The request body of `POST /orgs/{org}/app-teams`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppTeamsScoped, Error]
    """

    return (
        await asyncio_detailed(
            org=org,
            client=client,
            body=body,
        )
    ).parsed
