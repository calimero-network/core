from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.file_exports import FileExports
from typing import cast


def _get_kwargs(
    app: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/files/exports".format(
            app=app,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, FileExports]]:
    if response.status_code == 200:
        response_200 = FileExports.from_dict(response.json())

        return response_200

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, FileExports]]:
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
) -> Response[Union[Error, FileExports]]:
    """An app's export log

     The owner's switch of the app's file grants and its export log, the last 1000 rows: every export
    with a grant, logged before the file's record is answered, and the public reads each node served,
    counted per file and logged once a minute. The app's owner or an admin of its organization. `409
    FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.41.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, FileExports]]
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
) -> Optional[Union[Error, FileExports]]:
    """An app's export log

     The owner's switch of the app's file grants and its export log, the last 1000 rows: every export
    with a grant, logged before the file's record is answered, and the public reads each node served,
    counted per file and logged once a minute. The app's owner or an admin of its organization. `409
    FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.41.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, FileExports]
    """

    return sync_detailed(
        app=app,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, FileExports]]:
    """An app's export log

     The owner's switch of the app's file grants and its export log, the last 1000 rows: every export
    with a grant, logged before the file's record is answered, and the public reads each node served,
    counted per file and logged once a minute. The app's owner or an admin of its organization. `409
    FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.41.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, FileExports]]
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
) -> Optional[Union[Error, FileExports]]:
    """An app's export log

     The owner's switch of the app's file grants and its export log, the last 1000 rows: every export
    with a grant, logged before the file's record is answered, and the public reads each node served,
    counted per file and logged once a minute. The app's owner or an admin of its organization. `409
    FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.41.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, FileExports]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
        )
    ).parsed
