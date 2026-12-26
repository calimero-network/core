from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.presence_publish_body import PresencePublishBody
from ...models.presence_publish_response_200 import PresencePublishResponse200
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: PresencePublishBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/presence".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PresencePublishResponse200]]:
    if response.status_code == 200:
        response_200 = PresencePublishResponse200.from_dict(response.json())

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
) -> Response[Union[Error, PresencePublishResponse200]]:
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
    body: PresencePublishBody,
) -> Response[Union[Error, PresencePublishResponse200]]:
    """Publish presence

     The caller's presence state (hex), in sequence; not logged. A `null` (or absent) `state` retracts
    it. A member's `to` (at most 16 visitor keys, 64 lowercase hex) addresses the entry to those
    visitors too, once the cluster version brings `visitorPresence` (`409 FEATURE_NOT_ACTIVE` before). A
    visitor through one of the instance's public links publishes as `(visitor:<key>, link:<link>)`,
    where the release declares `visitors.presence`: members see it, no visitor does, and it addresses no
    one (`400 BAD_REQUEST` with `to`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (PresencePublishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PresencePublishResponse200]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    body: PresencePublishBody,
) -> Optional[Union[Error, PresencePublishResponse200]]:
    """Publish presence

     The caller's presence state (hex), in sequence; not logged. A `null` (or absent) `state` retracts
    it. A member's `to` (at most 16 visitor keys, 64 lowercase hex) addresses the entry to those
    visitors too, once the cluster version brings `visitorPresence` (`409 FEATURE_NOT_ACTIVE` before). A
    visitor through one of the instance's public links publishes as `(visitor:<key>, link:<link>)`,
    where the release declares `visitors.presence`: members see it, no visitor does, and it addresses no
    one (`400 BAD_REQUEST` with `to`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (PresencePublishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PresencePublishResponse200]
    """

    return sync_detailed(
        app=app,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    body: PresencePublishBody,
) -> Response[Union[Error, PresencePublishResponse200]]:
    """Publish presence

     The caller's presence state (hex), in sequence; not logged. A `null` (or absent) `state` retracts
    it. A member's `to` (at most 16 visitor keys, 64 lowercase hex) addresses the entry to those
    visitors too, once the cluster version brings `visitorPresence` (`409 FEATURE_NOT_ACTIVE` before). A
    visitor through one of the instance's public links publishes as `(visitor:<key>, link:<link>)`,
    where the release declares `visitors.presence`: members see it, no visitor does, and it addresses no
    one (`400 BAD_REQUEST` with `to`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (PresencePublishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PresencePublishResponse200]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    body: PresencePublishBody,
) -> Optional[Union[Error, PresencePublishResponse200]]:
    """Publish presence

     The caller's presence state (hex), in sequence; not logged. A `null` (or absent) `state` retracts
    it. A member's `to` (at most 16 visitor keys, 64 lowercase hex) addresses the entry to those
    visitors too, once the cluster version brings `visitorPresence` (`409 FEATURE_NOT_ACTIVE` before). A
    visitor through one of the instance's public links publishes as `(visitor:<key>, link:<link>)`,
    where the release declares `visitors.presence`: members see it, no visitor does, and it addresses no
    one (`400 BAD_REQUEST` with `to`).

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        body (PresencePublishBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PresencePublishResponse200]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
