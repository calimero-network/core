from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.file_export import FileExport
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    id: str,
    *,
    grant: Union[Unset, str] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["grant"] = grant

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/files/{id}/export".format(
            app=app,
            id=id,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, FileExport]]:
    if response.status_code == 200:
        response_200 = FileExport.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, FileExport]]:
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
    client: AuthenticatedClient,
    grant: Union[Unset, str] = UNSET,
) -> Response[Union[Error, FileExport]]:
    """A file's record, to export it

     The owner and the organization's members, 30 a minute per account; or, with `grant`, an export grant
    one of the app's runs made (`runs.grant-export`, a release declaring `files.grants = export`) for
    the caller, a person or API key who reaches the app, until it expires (at most 10 minutes), 300 a
    minute per app; a grant that does not hold, or any grant while the app's owner turned its file
    grants off (`POST .../files/grants`), is `404`, and below cluster version 1.0.0-rc.41 `409
    FEATURE_NOT_ACTIVE`. Each export with a grant is logged in the app's export log before the record is
    answered (`GET .../files/exports`); one the log cannot take is `503`. Answers the file's size,
    SHA-256 and `segments` (each one's hash, hex); the client then fetches each segment from
    `segments/{k}` and checks it against its hash, and the whole against the size and SHA-256. A file is
    not encrypted on its own: it moves only over the sealed channel.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        id (str):
        grant (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, FileExport]]
    """

    kwargs = _get_kwargs(
        app=app,
        id=id,
        grant=grant,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    id: str,
    *,
    client: AuthenticatedClient,
    grant: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, FileExport]]:
    """A file's record, to export it

     The owner and the organization's members, 30 a minute per account; or, with `grant`, an export grant
    one of the app's runs made (`runs.grant-export`, a release declaring `files.grants = export`) for
    the caller, a person or API key who reaches the app, until it expires (at most 10 minutes), 300 a
    minute per app; a grant that does not hold, or any grant while the app's owner turned its file
    grants off (`POST .../files/grants`), is `404`, and below cluster version 1.0.0-rc.41 `409
    FEATURE_NOT_ACTIVE`. Each export with a grant is logged in the app's export log before the record is
    answered (`GET .../files/exports`); one the log cannot take is `503`. Answers the file's size,
    SHA-256 and `segments` (each one's hash, hex); the client then fetches each segment from
    `segments/{k}` and checks it against its hash, and the whole against the size and SHA-256. A file is
    not encrypted on its own: it moves only over the sealed channel.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        id (str):
        grant (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, FileExport]
    """

    return sync_detailed(
        app=app,
        id=id,
        client=client,
        grant=grant,
    ).parsed


async def asyncio_detailed(
    app: str,
    id: str,
    *,
    client: AuthenticatedClient,
    grant: Union[Unset, str] = UNSET,
) -> Response[Union[Error, FileExport]]:
    """A file's record, to export it

     The owner and the organization's members, 30 a minute per account; or, with `grant`, an export grant
    one of the app's runs made (`runs.grant-export`, a release declaring `files.grants = export`) for
    the caller, a person or API key who reaches the app, until it expires (at most 10 minutes), 300 a
    minute per app; a grant that does not hold, or any grant while the app's owner turned its file
    grants off (`POST .../files/grants`), is `404`, and below cluster version 1.0.0-rc.41 `409
    FEATURE_NOT_ACTIVE`. Each export with a grant is logged in the app's export log before the record is
    answered (`GET .../files/exports`); one the log cannot take is `503`. Answers the file's size,
    SHA-256 and `segments` (each one's hash, hex); the client then fetches each segment from
    `segments/{k}` and checks it against its hash, and the whole against the size and SHA-256. A file is
    not encrypted on its own: it moves only over the sealed channel.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        id (str):
        grant (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, FileExport]]
    """

    kwargs = _get_kwargs(
        app=app,
        id=id,
        grant=grant,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    id: str,
    *,
    client: AuthenticatedClient,
    grant: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, FileExport]]:
    """A file's record, to export it

     The owner and the organization's members, 30 a minute per account; or, with `grant`, an export grant
    one of the app's runs made (`runs.grant-export`, a release declaring `files.grants = export`) for
    the caller, a person or API key who reaches the app, until it expires (at most 10 minutes), 300 a
    minute per app; a grant that does not hold, or any grant while the app's owner turned its file
    grants off (`POST .../files/grants`), is `404`, and below cluster version 1.0.0-rc.41 `409
    FEATURE_NOT_ACTIVE`. Each export with a grant is logged in the app's export log before the record is
    answered (`GET .../files/exports`); one the log cannot take is `503`. Answers the file's size,
    SHA-256 and `segments` (each one's hash, hex); the client then fetches each segment from
    `segments/{k}` and checks it against its hash, and the whole against the size and SHA-256. A file is
    not encrypted on its own: it moves only over the sealed channel.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        id (str):
        grant (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, FileExport]
    """

    return (
        await asyncio_detailed(
            app=app,
            id=id,
            client=client,
            grant=grant,
        )
    ).parsed
