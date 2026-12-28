from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.public_link_bodies_body import PublicLinkBodiesBody
from ...models.public_link_bodies_response_200 import PublicLinkBodiesResponse200
from typing import cast


def _get_kwargs(
    app: str,
    link: str,
    *,
    body: PublicLinkBodiesBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/public-links/{link}".format(
            app=app,
            link=link,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PublicLinkBodiesResponse200]]:
    if response.status_code == 200:
        response_200 = PublicLinkBodiesResponse200.from_dict(response.json())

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
) -> Response[Union[Error, PublicLinkBodiesResponse200]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    link: str,
    *,
    client: AuthenticatedClient,
    body: PublicLinkBodiesBody,
) -> Response[Union[Error, PublicLinkBodiesResponse200]]:
    """Set the bodies a public link takes

     `maxBodyBytes` (0 to 16 MiB; 0: none) is the largest byte body one visitor's call may send through
    the link, to a method that takes visitors' bodies in a release that declares `visitors.bodies`.
    Whoever may change the instance's access; needs a cluster version that brings `visitorBodies`. The
    link keeps its other terms. `412` first.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        link (str):
        body (PublicLinkBodiesBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PublicLinkBodiesResponse200]]
    """

    kwargs = _get_kwargs(
        app=app,
        link=link,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    link: str,
    *,
    client: AuthenticatedClient,
    body: PublicLinkBodiesBody,
) -> Optional[Union[Error, PublicLinkBodiesResponse200]]:
    """Set the bodies a public link takes

     `maxBodyBytes` (0 to 16 MiB; 0: none) is the largest byte body one visitor's call may send through
    the link, to a method that takes visitors' bodies in a release that declares `visitors.bodies`.
    Whoever may change the instance's access; needs a cluster version that brings `visitorBodies`. The
    link keeps its other terms. `412` first.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        link (str):
        body (PublicLinkBodiesBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PublicLinkBodiesResponse200]
    """

    return sync_detailed(
        app=app,
        link=link,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    link: str,
    *,
    client: AuthenticatedClient,
    body: PublicLinkBodiesBody,
) -> Response[Union[Error, PublicLinkBodiesResponse200]]:
    """Set the bodies a public link takes

     `maxBodyBytes` (0 to 16 MiB; 0: none) is the largest byte body one visitor's call may send through
    the link, to a method that takes visitors' bodies in a release that declares `visitors.bodies`.
    Whoever may change the instance's access; needs a cluster version that brings `visitorBodies`. The
    link keeps its other terms. `412` first.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        link (str):
        body (PublicLinkBodiesBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PublicLinkBodiesResponse200]]
    """

    kwargs = _get_kwargs(
        app=app,
        link=link,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    link: str,
    *,
    client: AuthenticatedClient,
    body: PublicLinkBodiesBody,
) -> Optional[Union[Error, PublicLinkBodiesResponse200]]:
    """Set the bodies a public link takes

     `maxBodyBytes` (0 to 16 MiB; 0: none) is the largest byte body one visitor's call may send through
    the link, to a method that takes visitors' bodies in a release that declares `visitors.bodies`.
    Whoever may change the instance's access; needs a cluster version that brings `visitorBodies`. The
    link keeps its other terms. `412` first.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        link (str):
        body (PublicLinkBodiesBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PublicLinkBodiesResponse200]
    """

    return (
        await asyncio_detailed(
            app=app,
            link=link,
            client=client,
            body=body,
        )
    ).parsed
