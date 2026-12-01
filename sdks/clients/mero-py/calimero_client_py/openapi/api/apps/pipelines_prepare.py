from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.pipeline_prepared import PipelinePrepared
from typing import cast


def _get_kwargs(
    app: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/pipeline-runs/prepare".format(
            app=app,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PipelinePrepared]]:
    if response.status_code == 200:
        response_200 = PipelinePrepared.from_dict(response.json())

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
) -> Response[Union[Error, PipelinePrepared]]:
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
) -> Response[Union[Error, PipelinePrepared]]:
    """Prepare a pipeline run

     The owner and the organization's members. Reserves a run: upload its inputs with `run` on a file
    upload, sealed under the run's own key from the first byte, then start it with `run` on the start. A
    run not started in `expiresInSecs` is dropped and its key shredded; an app holds a few at once and
    an account at most four.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelinePrepared]]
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
) -> Optional[Union[Error, PipelinePrepared]]:
    """Prepare a pipeline run

     The owner and the organization's members. Reserves a run: upload its inputs with `run` on a file
    upload, sealed under the run's own key from the first byte, then start it with `run` on the start. A
    run not started in `expiresInSecs` is dropped and its key shredded; an app holds a few at once and
    an account at most four.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelinePrepared]
    """

    return sync_detailed(
        app=app,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, PipelinePrepared]]:
    """Prepare a pipeline run

     The owner and the organization's members. Reserves a run: upload its inputs with `run` on a file
    upload, sealed under the run's own key from the first byte, then start it with `run` on the start. A
    run not started in `expiresInSecs` is dropped and its key shredded; an app holds a few at once and
    an account at most four.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelinePrepared]]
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
) -> Optional[Union[Error, PipelinePrepared]]:
    """Prepare a pipeline run

     The owner and the organization's members. Reserves a run: upload its inputs with `run` on a file
    upload, sealed under the run's own key from the first byte, then start it with `run` on the start. A
    run not started in `expiresInSecs` is dropped and its key shredded; an app holds a few at once and
    an account at most four.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelinePrepared]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
        )
    ).parsed
