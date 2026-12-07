from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.pipeline_input import PipelineInput
from ...types import File, FileTypes
from io import BytesIO
from typing import cast


def _get_kwargs(
    app: str,
    name: str,
    *,
    body: File,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/pipelines/{name}/inputs".format(
            app=app,
            name=name,
        ),
    }

    _kwargs["content"] = body.payload

    headers["Content-Type"] = "application/octet-stream"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PipelineInput]]:
    if response.status_code == 200:
        response_200 = PipelineInput.from_dict(response.json())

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

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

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
) -> Response[Union[Error, PipelineInput]]:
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
    body: File,
) -> Response[Union[Error, PipelineInput]]:
    """Add a pipeline input

     Who may start a run of the pipeline (a pipeline key only one it names). The body, up to 16 MiB,
    becomes a file of the app with the request's content type, charged to the app's payer, on a majority
    of its replicas; `id` is what a start names in `inputs`. It is held an hour unless a run takes it
    in, and counts toward the unused-body caps of `POST /apps/{app}/methods/{method}` until then.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        name (str):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineInput]]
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
    body: File,
) -> Optional[Union[Error, PipelineInput]]:
    """Add a pipeline input

     Who may start a run of the pipeline (a pipeline key only one it names). The body, up to 16 MiB,
    becomes a file of the app with the request's content type, charged to the app's payer, on a majority
    of its replicas; `id` is what a start names in `inputs`. It is held an hour unless a run takes it
    in, and counts toward the unused-body caps of `POST /apps/{app}/methods/{method}` until then.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        name (str):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineInput]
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
    body: File,
) -> Response[Union[Error, PipelineInput]]:
    """Add a pipeline input

     Who may start a run of the pipeline (a pipeline key only one it names). The body, up to 16 MiB,
    becomes a file of the app with the request's content type, charged to the app's payer, on a majority
    of its replicas; `id` is what a start names in `inputs`. It is held an hour unless a run takes it
    in, and counts toward the unused-body caps of `POST /apps/{app}/methods/{method}` until then.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        name (str):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineInput]]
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
    body: File,
) -> Optional[Union[Error, PipelineInput]]:
    """Add a pipeline input

     Who may start a run of the pipeline (a pipeline key only one it names). The body, up to 16 MiB,
    becomes a file of the app with the request's content type, charged to the app's payer, on a majority
    of its replicas; `id` is what a start names in `inputs`. It is held an hour unless a run takes it
    in, and counts toward the unused-body caps of `POST /apps/{app}/methods/{method}` until then.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        name (str):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineInput]
    """

    return (
        await asyncio_detailed(
            app=app,
            name=name,
            client=client,
            body=body,
        )
    ).parsed
