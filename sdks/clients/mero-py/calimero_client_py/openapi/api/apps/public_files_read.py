from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...types import File, FileTypes
from io import BytesIO
from typing import cast


def _get_kwargs(
    app: str,
    id: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/files/{id}/public".format(
            app=app,
            id=id,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, File]]:
    if response.status_code == 200:
        response_200 = File(payload=BytesIO(response.content))

        return response_200

    if response.status_code == 404:
        response_404 = Error.from_dict(response.json())

        return response_404

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, File]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    id: str,
    *,
    client: Union[AuthenticatedClient, Client],
) -> Response[Union[Error, File]]:
    """Read a public file

     The file's bytes, with its content type (`application/octet-stream` for none), for anyone: a file
    one of the app's runs asked to make public (`runs.request-public`, a release declaring
    `files.grants` `public`) and the app's owner or an admin of its organization approved. Also served
    in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-Origin: *`), so a
    browser's `<img>` reads it; sandboxed by `Content-Security-Policy` and cached at most 60 s. Any
    other file, an app whose release no longer declares public files, a file made private again, or any
    file while the app's owner turned its file grants off is `404`. Each node counts the reads it serves
    per file and logs them in the app's export log once a minute. At most 600 reads a minute per app per
    node (`429 TOO_MANY_READS`); `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.40.

    **Who:** anyone.

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
        id=id,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    id: str,
    *,
    client: Union[AuthenticatedClient, Client],
) -> Optional[Union[Error, File]]:
    """Read a public file

     The file's bytes, with its content type (`application/octet-stream` for none), for anyone: a file
    one of the app's runs asked to make public (`runs.request-public`, a release declaring
    `files.grants` `public`) and the app's owner or an admin of its organization approved. Also served
    in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-Origin: *`), so a
    browser's `<img>` reads it; sandboxed by `Content-Security-Policy` and cached at most 60 s. Any
    other file, an app whose release no longer declares public files, a file made private again, or any
    file while the app's owner turned its file grants off is `404`. Each node counts the reads it serves
    per file and logs them in the app's export log once a minute. At most 600 reads a minute per app per
    node (`429 TOO_MANY_READS`); `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.40.

    **Who:** anyone.

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return sync_detailed(
        app=app,
        id=id,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    id: str,
    *,
    client: Union[AuthenticatedClient, Client],
) -> Response[Union[Error, File]]:
    """Read a public file

     The file's bytes, with its content type (`application/octet-stream` for none), for anyone: a file
    one of the app's runs asked to make public (`runs.request-public`, a release declaring
    `files.grants` `public`) and the app's owner or an admin of its organization approved. Also served
    in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-Origin: *`), so a
    browser's `<img>` reads it; sandboxed by `Content-Security-Policy` and cached at most 60 s. Any
    other file, an app whose release no longer declares public files, a file made private again, or any
    file while the app's owner turned its file grants off is `404`. Each node counts the reads it serves
    per file and logs them in the app's export log once a minute. At most 600 reads a minute per app per
    node (`429 TOO_MANY_READS`); `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.40.

    **Who:** anyone.

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
        id=id,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    id: str,
    *,
    client: Union[AuthenticatedClient, Client],
) -> Optional[Union[Error, File]]:
    """Read a public file

     The file's bytes, with its content type (`application/octet-stream` for none), for anyone: a file
    one of the app's runs asked to make public (`runs.request-public`, a release declaring
    `files.grants` `public`) and the app's owner or an admin of its organization approved. Also served
    in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-Origin: *`), so a
    browser's `<img>` reads it; sandboxed by `Content-Security-Policy` and cached at most 60 s. Any
    other file, an app whose release no longer declares public files, a file made private again, or any
    file while the app's owner turned its file grants off is `404`. Each node counts the reads it serves
    per file and logs them in the app's export log once a minute. At most 600 reads a minute per app per
    node (`429 TOO_MANY_READS`); `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.0-rc.40.

    **Who:** anyone.

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return (
        await asyncio_detailed(
            app=app,
            id=id,
            client=client,
        )
    ).parsed
