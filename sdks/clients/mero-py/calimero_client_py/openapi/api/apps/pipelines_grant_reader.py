from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.pipeline_reader_set import PipelineReaderSet
from typing import cast


def _get_kwargs(
    app: str,
    run: str,
    account: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/apps/{app}/pipeline-runs/{run}/readers/{account}".format(
            app=app,
            run=run,
            account=account,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PipelineReaderSet]]:
    if response.status_code == 200:
        response_200 = PipelineReaderSet.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PipelineReaderSet]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    run: str,
    account: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, PipelineReaderSet]]:
    """Let an account read a pipeline run

     An owner of the app's organization lets the account read the run's files, results and text, as its
    starter does. At most 32 accounts per run; the grant goes with the run's record.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        account (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineReaderSet]]
    """

    kwargs = _get_kwargs(
        app=app,
        run=run,
        account=account,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    run: str,
    account: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, PipelineReaderSet]]:
    """Let an account read a pipeline run

     An owner of the app's organization lets the account read the run's files, results and text, as its
    starter does. At most 32 accounts per run; the grant goes with the run's record.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        account (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineReaderSet]
    """

    return sync_detailed(
        app=app,
        run=run,
        account=account,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    run: str,
    account: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, PipelineReaderSet]]:
    """Let an account read a pipeline run

     An owner of the app's organization lets the account read the run's files, results and text, as its
    starter does. At most 32 accounts per run; the grant goes with the run's record.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        account (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineReaderSet]]
    """

    kwargs = _get_kwargs(
        app=app,
        run=run,
        account=account,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    run: str,
    account: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, PipelineReaderSet]]:
    """Let an account read a pipeline run

     An owner of the app's organization lets the account read the run's files, results and text, as its
    starter does. At most 32 accounts per run; the grant goes with the run's record.

    **Who:** signed in (a session or an API key).

    Args:
        app (str):
        run (str):
        account (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineReaderSet]
    """

    return (
        await asyncio_detailed(
            app=app,
            run=run,
            account=account,
            client=client,
        )
    ).parsed
