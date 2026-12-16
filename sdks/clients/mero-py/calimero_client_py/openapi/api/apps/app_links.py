from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_link_list import AppLinkList
from ...models.error import Error
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    *,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["cursor"] = cursor

    params["limit"] = limit

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/links".format(
            app=app,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppLinkList, Error]]:
    if response.status_code == 200:
        response_200 = AppLinkList.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[AppLinkList, Error]]:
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
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[AppLinkList, Error]]:
    """List an app's links to the apps its release uses

     One row per reference (`uses`) of the release the app runs, with the app linked under it: a member
    made with the instance (`mode: create`) or an app its owner attached (`mode: attach`), `null` when
    none. `version` is the release that app runs and `inRange` whether it is inside the reference's
    range (`null` with nothing linked). A link the release no longer names is listed with `package`,
    `range` and `mode` `null`.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppLinkList, Error]]
    """

    kwargs = _get_kwargs(
        app=app,
        cursor=cursor,
        limit=limit,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[AppLinkList, Error]]:
    """List an app's links to the apps its release uses

     One row per reference (`uses`) of the release the app runs, with the app linked under it: a member
    made with the instance (`mode: create`) or an app its owner attached (`mode: attach`), `null` when
    none. `version` is the release that app runs and `inRange` whether it is inside the reference's
    range (`null` with nothing linked). A link the release no longer names is listed with `package`,
    `range` and `mode` `null`.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppLinkList, Error]
    """

    return sync_detailed(
        app=app,
        client=client,
        cursor=cursor,
        limit=limit,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Response[Union[AppLinkList, Error]]:
    """List an app's links to the apps its release uses

     One row per reference (`uses`) of the release the app runs, with the app linked under it: a member
    made with the instance (`mode: create`) or an app its owner attached (`mode: attach`), `null` when
    none. `version` is the release that app runs and `inRange` whether it is inside the reference's
    range (`null` with nothing linked). A link the release no longer names is listed with `package`,
    `range` and `mode` `null`.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppLinkList, Error]]
    """

    kwargs = _get_kwargs(
        app=app,
        cursor=cursor,
        limit=limit,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    cursor: Union[Unset, str] = UNSET,
    limit: Union[Unset, int] = UNSET,
) -> Optional[Union[AppLinkList, Error]]:
    """List an app's links to the apps its release uses

     One row per reference (`uses`) of the release the app runs, with the app linked under it: a member
    made with the instance (`mode: create`) or an app its owner attached (`mode: attach`), `null` when
    none. `version` is the release that app runs and `inRange` whether it is inside the reference's
    range (`null` with nothing linked). A link the release no longer names is listed with `package`,
    `range` and `mode` `null`.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        cursor (Union[Unset, str]):
        limit (Union[Unset, int]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppLinkList, Error]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            cursor=cursor,
            limit=limit,
        )
    ).parsed
