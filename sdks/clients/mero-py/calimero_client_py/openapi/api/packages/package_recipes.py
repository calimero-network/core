from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.release_recipes import ReleaseRecipes
from typing import cast


def _get_kwargs(
    package: str,
    version: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/packages/{package}/{version}/recipes".format(
            package=package,
            version=version,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, ReleaseRecipes]]:
    if response.status_code == 200:
        response_200 = ReleaseRecipes.from_dict(response.json())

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
) -> Response[Union[Error, ReleaseRecipes]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    package: str,
    version: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, ReleaseRecipes]]:
    """A release's recipes

     The recipes the release ships, by name: the SHA-256 `hash` and the `source` of each, as signed. They
    are never compiled or resolved at install, so one may name a module that is not installed. `404` for
    a release the caller may not see.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        version (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, ReleaseRecipes]]
    """

    kwargs = _get_kwargs(
        package=package,
        version=version,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    package: str,
    version: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, ReleaseRecipes]]:
    """A release's recipes

     The recipes the release ships, by name: the SHA-256 `hash` and the `source` of each, as signed. They
    are never compiled or resolved at install, so one may name a module that is not installed. `404` for
    a release the caller may not see.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        version (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, ReleaseRecipes]
    """

    return sync_detailed(
        package=package,
        version=version,
        client=client,
    ).parsed


async def asyncio_detailed(
    package: str,
    version: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, ReleaseRecipes]]:
    """A release's recipes

     The recipes the release ships, by name: the SHA-256 `hash` and the `source` of each, as signed. They
    are never compiled or resolved at install, so one may name a module that is not installed. `404` for
    a release the caller may not see.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        version (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, ReleaseRecipes]]
    """

    kwargs = _get_kwargs(
        package=package,
        version=version,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    package: str,
    version: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, ReleaseRecipes]]:
    """A release's recipes

     The recipes the release ships, by name: the SHA-256 `hash` and the `source` of each, as signed. They
    are never compiled or resolved at install, so one may name a module that is not installed. `404` for
    a release the caller may not see.

    **Who:** signed in (a session or an API key).

    Args:
        package (str):
        version (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, ReleaseRecipes]
    """

    return (
        await asyncio_detailed(
            package=package,
            version=version,
            client=client,
        )
    ).parsed
