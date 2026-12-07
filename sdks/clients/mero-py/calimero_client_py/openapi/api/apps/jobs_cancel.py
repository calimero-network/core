from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.job_cancelled import JobCancelled
from typing import cast


def _get_kwargs(
    app: str,
    job: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/jobs/{job}/cancel".format(
            app=app,
            job=job,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, JobCancelled]]:
    if response.status_code == 200:
        response_200 = JobCancelled.from_dict(response.json())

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
) -> Response[Union[Error, JobCancelled]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    job: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, JobCancelled]]:
    """Cancel a job

     The app's owner only; an API key is refused. The job ends `cancelled` and its active runs stop; its
    pending deliveries still go out. The submitter cancels from the app with `jobs.cancel`.

    **Who:** a passkey session (an API key is refused).

    Args:
        app (str):
        job (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, JobCancelled]]
    """

    kwargs = _get_kwargs(
        app=app,
        job=job,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    job: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, JobCancelled]]:
    """Cancel a job

     The app's owner only; an API key is refused. The job ends `cancelled` and its active runs stop; its
    pending deliveries still go out. The submitter cancels from the app with `jobs.cancel`.

    **Who:** a passkey session (an API key is refused).

    Args:
        app (str):
        job (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, JobCancelled]
    """

    return sync_detailed(
        app=app,
        job=job,
        client=client,
    ).parsed


async def asyncio_detailed(
    app: str,
    job: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, JobCancelled]]:
    """Cancel a job

     The app's owner only; an API key is refused. The job ends `cancelled` and its active runs stop; its
    pending deliveries still go out. The submitter cancels from the app with `jobs.cancel`.

    **Who:** a passkey session (an API key is refused).

    Args:
        app (str):
        job (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, JobCancelled]]
    """

    kwargs = _get_kwargs(
        app=app,
        job=job,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    job: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, JobCancelled]]:
    """Cancel a job

     The app's owner only; an API key is refused. The job ends `cancelled` and its active runs stop; its
    pending deliveries still go out. The submitter cancels from the app with `jobs.cancel`.

    **Who:** a passkey session (an API key is refused).

    Args:
        app (str):
        job (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, JobCancelled]
    """

    return (
        await asyncio_detailed(
            app=app,
            job=job,
            client=client,
        )
    ).parsed
