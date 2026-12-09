from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_link_body import AppLinkBody
from ...models.error import Error
from ...models.link_row import LinkRow
from typing import cast


def _get_kwargs(
    app: str,
    name: str,
    *,
    body: AppLinkBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/apps/{app}/links/{name}".format(
            app=app,
            name=name,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, LinkRow]]:
    if response.status_code == 200:
        response_200 = LinkRow.from_dict(response.json())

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
) -> Response[Union[Error, LinkRow]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: AppLinkBody,
) -> Response[Union[Error, LinkRow]]:
    """Attach an app to one of an app's references

     `name` is an `attach` reference of the release the app runs, and `app` an app of the same
    organization that runs its package; the caller manages both. One outside the reference's range is
    attached anyway and answered `inRange: false`, and the consent page warns about it on later
    upgrades: an attached app is never upgraded with the instance. `env::linked(name)` answers it from
    the next run on. Answers the link as `GET /apps/{app}/links` lists it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        name (str):
        body (AppLinkBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, LinkRow]]
    """

    kwargs = _get_kwargs(
        app=app,
        name=name,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: AppLinkBody,
) -> Optional[Union[Error, LinkRow]]:
    """Attach an app to one of an app's references

     `name` is an `attach` reference of the release the app runs, and `app` an app of the same
    organization that runs its package; the caller manages both. One outside the reference's range is
    attached anyway and answered `inRange: false`, and the consent page warns about it on later
    upgrades: an attached app is never upgraded with the instance. `env::linked(name)` answers it from
    the next run on. Answers the link as `GET /apps/{app}/links` lists it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        name (str):
        body (AppLinkBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, LinkRow]
    """

    return sync_detailed(
        app=app,
        name=name,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: AppLinkBody,
) -> Response[Union[Error, LinkRow]]:
    """Attach an app to one of an app's references

     `name` is an `attach` reference of the release the app runs, and `app` an app of the same
    organization that runs its package; the caller manages both. One outside the reference's range is
    attached anyway and answered `inRange: false`, and the consent page warns about it on later
    upgrades: an attached app is never upgraded with the instance. `env::linked(name)` answers it from
    the next run on. Answers the link as `GET /apps/{app}/links` lists it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        name (str):
        body (AppLinkBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, LinkRow]]
    """

    kwargs = _get_kwargs(
        app=app,
        name=name,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    name: str,
    *,
    client: AuthenticatedClient,
    body: AppLinkBody,
) -> Optional[Union[Error, LinkRow]]:
    """Attach an app to one of an app's references

     `name` is an `attach` reference of the release the app runs, and `app` an app of the same
    organization that runs its package; the caller manages both. One outside the reference's range is
    attached anyway and answered `inRange: false`, and the consent page warns about it on later
    upgrades: an attached app is never upgraded with the instance. `env::linked(name)` answers it from
    the next run on. Answers the link as `GET /apps/{app}/links` lists it.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        name (str):
        body (AppLinkBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, LinkRow]
    """

    return (
        await asyncio_detailed(
            app=app,
            name=name,
            client=client,
            body=body,
        )
    ).parsed
