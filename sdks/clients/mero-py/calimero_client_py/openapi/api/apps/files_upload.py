from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.file_stored import FileStored
from ...types import File, FileTypes
from ...types import UNSET, Unset
from io import BytesIO
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    *,
    body: File,
    run: Union[Unset, str] = UNSET,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    params: dict[str, Any] = {}

    params["run"] = run

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/files".format(
            app=app,
        ),
        "params": params,
    }

    _kwargs["content"] = body.payload

    headers["Content-Type"] = "application/octet-stream"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, FileStored]]:
    if response.status_code == 200:
        response_200 = FileStored.from_dict(response.json())

        return response_200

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

    if response.status_code == 410:
        response_410 = Error.from_dict(response.json())

        return response_410

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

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
) -> Response[Union[Error, FileStored]]:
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
    body: File,
    run: Union[Unset, str] = UNSET,
) -> Response[Union[Error, FileStored]]:
    """Upload a sealed file

     Up to 16 MiB in one request; the owner and the organization's members. With `run`, the file is
    sealed under a prepared run's key (`POST /apps/{app}/pipeline-runs/prepare`) and no other; only the
    account that prepared the run may.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (Union[Unset, str]):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, FileStored]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
        run=run,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    body: File,
    run: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, FileStored]]:
    """Upload a sealed file

     Up to 16 MiB in one request; the owner and the organization's members. With `run`, the file is
    sealed under a prepared run's key (`POST /apps/{app}/pipeline-runs/prepare`) and no other; only the
    account that prepared the run may.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (Union[Unset, str]):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, FileStored]
    """

    return sync_detailed(
        app=app,
        client=client,
        body=body,
        run=run,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    body: File,
    run: Union[Unset, str] = UNSET,
) -> Response[Union[Error, FileStored]]:
    """Upload a sealed file

     Up to 16 MiB in one request; the owner and the organization's members. With `run`, the file is
    sealed under a prepared run's key (`POST /apps/{app}/pipeline-runs/prepare`) and no other; only the
    account that prepared the run may.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (Union[Unset, str]):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, FileStored]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
        run=run,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    body: File,
    run: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, FileStored]]:
    """Upload a sealed file

     Up to 16 MiB in one request; the owner and the organization's members. With `run`, the file is
    sealed under a prepared run's key (`POST /apps/{app}/pipeline-runs/prepare`) and no other; only the
    account that prepared the run may.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (Union[Unset, str]):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, FileStored]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
            run=run,
        )
    ).parsed
