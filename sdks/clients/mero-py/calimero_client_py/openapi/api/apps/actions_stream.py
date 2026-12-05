from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from typing import cast


def _get_kwargs(
    app: str,
    id: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/actions/{id}/stream".format(
            app=app,
            id=id,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, str]]:
    if response.status_code == 200:
        response_200 = response.text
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
) -> Response[Union[Error, str]]:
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
) -> Response[Union[Error, str]]:
    r"""An action's live answer as server-sent events

     The redacted text of each streamed answer the action reads (an outbound request with `calimero-
    stream: sse`, at the JSON Pointer its credential's binding declares as `stream.text`), as the node
    reads it: for the account that started the action only, from any node; anyone else gets the `404` of
    an action that does not exist. A subscriber gets what was sent so far first. Kept in memory on the
    node running the action, never logged or replicated: at most 1 MiB per action (past it, `end` with
    `failed: \"stream too large\"`; the app's answer stays whole), and 60 s after the end.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, str]]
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
    client: AuthenticatedClient,
) -> Optional[Union[Error, str]]:
    r"""An action's live answer as server-sent events

     The redacted text of each streamed answer the action reads (an outbound request with `calimero-
    stream: sse`, at the JSON Pointer its credential's binding declares as `stream.text`), as the node
    reads it: for the account that started the action only, from any node; anyone else gets the `404` of
    an action that does not exist. A subscriber gets what was sent so far first. Kept in memory on the
    node running the action, never logged or replicated: at most 1 MiB per action (past it, `end` with
    `failed: \"stream too large\"`; the app's answer stays whole), and 60 s after the end.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, str]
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
    client: AuthenticatedClient,
) -> Response[Union[Error, str]]:
    r"""An action's live answer as server-sent events

     The redacted text of each streamed answer the action reads (an outbound request with `calimero-
    stream: sse`, at the JSON Pointer its credential's binding declares as `stream.text`), as the node
    reads it: for the account that started the action only, from any node; anyone else gets the `404` of
    an action that does not exist. A subscriber gets what was sent so far first. Kept in memory on the
    node running the action, never logged or replicated: at most 1 MiB per action (past it, `end` with
    `failed: \"stream too large\"`; the app's answer stays whole), and 60 s after the end.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, str]]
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
    client: AuthenticatedClient,
) -> Optional[Union[Error, str]]:
    r"""An action's live answer as server-sent events

     The redacted text of each streamed answer the action reads (an outbound request with `calimero-
    stream: sse`, at the JSON Pointer its credential's binding declares as `stream.text`), as the node
    reads it: for the account that started the action only, from any node; anyone else gets the `404` of
    an action that does not exist. A subscriber gets what was sent so far first. Kept in memory on the
    node running the action, never logged or replicated: at most 1 MiB per action (past it, `end` with
    `failed: \"stream too large\"`; the app's answer stays whole), and 60 s after the end.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        id (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, str]
    """

    return (
        await asyncio_detailed(
            app=app,
            id=id,
            client=client,
        )
    ).parsed
