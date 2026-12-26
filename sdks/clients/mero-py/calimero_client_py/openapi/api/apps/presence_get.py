from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.presence_list import PresenceList
from typing import cast


def _get_kwargs(
    app: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/presence".format(
            app=app,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PresenceList]]:
    if response.status_code == 200:
        response_200 = PresenceList.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PresenceList]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, PresenceList]]:
    """Who is present

     One entry per present device (a session's passkey, or an API key): its account, device and state
    (hex). A visitor through one of the instance's public links, where its release declares
    `visitors.presence`, sees only the members' entries addressed to it (`403 VISITOR_ONLY` where the
    release does not, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings `visitorPresence`);
    each request takes one of the link's `ratePerMinute` (`429 TOO_MANY_VISITS`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PresenceList]]
    """

    kwargs = _get_kwargs(
        app=app,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, PresenceList]]:
    """Who is present

     One entry per present device (a session's passkey, or an API key): its account, device and state
    (hex). A visitor through one of the instance's public links, where its release declares
    `visitors.presence`, sees only the members' entries addressed to it (`403 VISITOR_ONLY` where the
    release does not, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings `visitorPresence`);
    each request takes one of the link's `ratePerMinute` (`429 TOO_MANY_VISITS`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PresenceList]
    """

    return sync_detailed(
        app=app,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, PresenceList]]:
    """Who is present

     One entry per present device (a session's passkey, or an API key): its account, device and state
    (hex). A visitor through one of the instance's public links, where its release declares
    `visitors.presence`, sees only the members' entries addressed to it (`403 VISITOR_ONLY` where the
    release does not, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings `visitorPresence`);
    each request takes one of the link's `ratePerMinute` (`429 TOO_MANY_VISITS`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PresenceList]]
    """

    kwargs = _get_kwargs(
        app=app,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, PresenceList]]:
    """Who is present

     One entry per present device (a session's passkey, or an API key): its account, device and state
    (hex). A visitor through one of the instance's public links, where its release declares
    `visitors.presence`, sees only the members' entries addressed to it (`403 VISITOR_ONLY` where the
    release does not, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings `visitorPresence`);
    each request takes one of the link's `ratePerMinute` (`429 TOO_MANY_VISITS`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PresenceList]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
        )
    ).parsed
