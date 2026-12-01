from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.exports_export_run_body import ExportsExportRunBody
from ...models.pipeline_run_export import PipelineRunExport
from typing import cast


def _get_kwargs(
    app: str,
    run: str,
    *,
    body: ExportsExportRunBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/pipeline-runs/{run}/export".format(
            app=app,
            run=run,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PipelineRunExport]]:
    if response.status_code == 200:
        response_200 = PipelineRunExport.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PipelineRunExport]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    run: str,
    *,
    client: AuthenticatedClient,
    body: ExportsExportRunBody,
) -> Response[Union[Error, PipelineRunExport]]:
    """Export a pipeline run's outputs

     The run's starter, its organization's owners and the accounts granted it, who also handle the app's
    files (`403 FORBIDDEN` otherwise). For an ended run: every file its steps made, cached ones
    included, each with its data key wrapped to `recipient` as a file export answers it. However many
    files, one export of the account's 30 a minute.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        body (ExportsExportRunBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineRunExport]]
    """

    kwargs = _get_kwargs(
        app=app,
        run=run,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    run: str,
    *,
    client: AuthenticatedClient,
    body: ExportsExportRunBody,
) -> Optional[Union[Error, PipelineRunExport]]:
    """Export a pipeline run's outputs

     The run's starter, its organization's owners and the accounts granted it, who also handle the app's
    files (`403 FORBIDDEN` otherwise). For an ended run: every file its steps made, cached ones
    included, each with its data key wrapped to `recipient` as a file export answers it. However many
    files, one export of the account's 30 a minute.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        body (ExportsExportRunBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineRunExport]
    """

    return sync_detailed(
        app=app,
        run=run,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    run: str,
    *,
    client: AuthenticatedClient,
    body: ExportsExportRunBody,
) -> Response[Union[Error, PipelineRunExport]]:
    """Export a pipeline run's outputs

     The run's starter, its organization's owners and the accounts granted it, who also handle the app's
    files (`403 FORBIDDEN` otherwise). For an ended run: every file its steps made, cached ones
    included, each with its data key wrapped to `recipient` as a file export answers it. However many
    files, one export of the account's 30 a minute.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        body (ExportsExportRunBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineRunExport]]
    """

    kwargs = _get_kwargs(
        app=app,
        run=run,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    run: str,
    *,
    client: AuthenticatedClient,
    body: ExportsExportRunBody,
) -> Optional[Union[Error, PipelineRunExport]]:
    """Export a pipeline run's outputs

     The run's starter, its organization's owners and the accounts granted it, who also handle the app's
    files (`403 FORBIDDEN` otherwise). For an ended run: every file its steps made, cached ones
    included, each with its data key wrapped to `recipient` as a file export answers it. However many
    files, one export of the account's 30 a minute.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        body (ExportsExportRunBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineRunExport]
    """

    return (
        await asyncio_detailed(
            app=app,
            run=run,
            client=client,
            body=body,
        )
    ).parsed
