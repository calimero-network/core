from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.pipeline_run_list import PipelineRunList
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    *,
    limit: Union[Unset, str] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["limit"] = limit

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/pipeline-runs".format(
            app=app,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PipelineRunList]]:
    if response.status_code == 200:
        response_200 = PipelineRunList.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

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
) -> Response[Union[Error, PipelineRunList]]:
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
    limit: Union[Unset, str] = UNSET,
) -> Response[Union[Error, PipelineRunList]]:
    """An app's pipeline runs

     The recent runs, newest first, as `{ runs }`; `limit` 1 to 100. Each run as `GET
    /apps/{app}/pipeline-runs/{run}` shows it to the caller: in full only for the run's starter, its
    organization's owners and the accounts granted it. A pipeline key lists the runs of its pipelines.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        limit (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineRunList]]
    """

    kwargs = _get_kwargs(
        app=app,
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
    limit: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, PipelineRunList]]:
    """An app's pipeline runs

     The recent runs, newest first, as `{ runs }`; `limit` 1 to 100. Each run as `GET
    /apps/{app}/pipeline-runs/{run}` shows it to the caller: in full only for the run's starter, its
    organization's owners and the accounts granted it. A pipeline key lists the runs of its pipelines.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        limit (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineRunList]
    """

    return sync_detailed(
        app=app,
        client=client,
        limit=limit,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    limit: Union[Unset, str] = UNSET,
) -> Response[Union[Error, PipelineRunList]]:
    """An app's pipeline runs

     The recent runs, newest first, as `{ runs }`; `limit` 1 to 100. Each run as `GET
    /apps/{app}/pipeline-runs/{run}` shows it to the caller: in full only for the run's starter, its
    organization's owners and the accounts granted it. A pipeline key lists the runs of its pipelines.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        limit (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineRunList]]
    """

    kwargs = _get_kwargs(
        app=app,
        limit=limit,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    limit: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, PipelineRunList]]:
    """An app's pipeline runs

     The recent runs, newest first, as `{ runs }`; `limit` 1 to 100. Each run as `GET
    /apps/{app}/pipeline-runs/{run}` shows it to the caller: in full only for the run's starter, its
    organization's owners and the accounts granted it. A pipeline key lists the runs of its pipelines.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        limit (Union[Unset, str]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineRunList]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            limit=limit,
        )
    ).parsed
