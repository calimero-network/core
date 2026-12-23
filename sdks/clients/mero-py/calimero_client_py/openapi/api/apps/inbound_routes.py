from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.inbound_routes import InboundRoutes
from typing import cast


def _get_kwargs(
    app: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/inbound".format(
            app=app,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, InboundRoutes]]:
    if response.status_code == 200:
        response_200 = InboundRoutes.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, InboundRoutes]]:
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
) -> Response[Union[Error, InboundRoutes]]:
    """An app's inbound routes

     The inbound routes the release the instance runs declares: each route's name, its URL on this
    cluster (on a node that serves an apps domain), mode (`call` or `view`), HTTP methods, the scheme
    the node checks a request's signature with (`none`: anyone on the internet may call it), who may
    call it in words, and whether its managers have it on. The app's owner or an admin of its
    organization; anyone else is refused as for an app they cannot see.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, InboundRoutes]]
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
) -> Optional[Union[Error, InboundRoutes]]:
    """An app's inbound routes

     The inbound routes the release the instance runs declares: each route's name, its URL on this
    cluster (on a node that serves an apps domain), mode (`call` or `view`), HTTP methods, the scheme
    the node checks a request's signature with (`none`: anyone on the internet may call it), who may
    call it in words, and whether its managers have it on. The app's owner or an admin of its
    organization; anyone else is refused as for an app they cannot see.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, InboundRoutes]
    """

    return sync_detailed(
        app=app,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, InboundRoutes]]:
    """An app's inbound routes

     The inbound routes the release the instance runs declares: each route's name, its URL on this
    cluster (on a node that serves an apps domain), mode (`call` or `view`), HTTP methods, the scheme
    the node checks a request's signature with (`none`: anyone on the internet may call it), who may
    call it in words, and whether its managers have it on. The app's owner or an admin of its
    organization; anyone else is refused as for an app they cannot see.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, InboundRoutes]]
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
) -> Optional[Union[Error, InboundRoutes]]:
    """An app's inbound routes

     The inbound routes the release the instance runs declares: each route's name, its URL on this
    cluster (on a node that serves an apps domain), mode (`call` or `view`), HTTP methods, the scheme
    the node checks a request's signature with (`none`: anyone on the internet may call it), who may
    call it in words, and whether its managers have it on. The app's owner or an admin of its
    organization; anyone else is refused as for an app they cannot see.

    **Who:** an account holder (a passkey session not bound to an app's frontend).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, InboundRoutes]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
        )
    ).parsed
