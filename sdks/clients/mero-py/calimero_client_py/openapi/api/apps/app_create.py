from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_create_body import AppCreateBody
from ...models.app_created import AppCreated
from ...models.error import Error
from typing import cast


def _get_kwargs(
    *,
    body: AppCreateBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppCreated, Error]]:
    if response.status_code == 200:
        response_200 = AppCreated.from_dict(response.json())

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

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 422:
        response_422 = Error.from_dict(response.json())

        return response_422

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
) -> Response[Union[AppCreated, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: AppCreateBody,
) -> Response[Union[AppCreated, Error]]:
    """Create an app instance

     From a release (`package`, `version`, `service`), a deployment's offer (`deployment`), or an
    uploaded `bundle`. Every app is in an organization, chosen by the release's signed `instanceOrg` (a
    raw bundle: `either`): `standalone` makes a new organization with the instance (its name
    `newOrg.name`, else the instance's), and naming `org` is `400 STANDALONE_INSTANCE`; `org` goes into
    `org`, else the caller's only organization (`400 ORG_REQUIRED` with several, `409 NO_ORGANIZATION`
    with none; `newOrg` is `400 ORG_INSTANCE`); `either` goes into `org`, a new one when `newOrg` asks,
    else the caller's only one, else (none) a new one, `400 ORG_REQUIRED` with several. `grants` say who
    reaches it (#Grant; absent: the organization; empty: the owner alone; the single `access` mode of
    earlier releases is `400 ACCESS_REMOVED`, never read as no grants). `initArgs` go to the app's
    `init` and `metadata` is kept as given (both free-form JSON; `unit` in an instance from a
    deployment's `metadata` is `400 BAD_REQUEST`, the node's mark on the apps a release creates). An
    instance from a deployment past the cap the operator set on it is refused `429 QUOTA_EXCEEDED`
    before its organization or any app is made. Answers once `init` committed; `compute` says whether
    the app has a compute component.

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (AppCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppCreated, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    *,
    client: AuthenticatedClient,
    body: AppCreateBody,
) -> Optional[Union[AppCreated, Error]]:
    """Create an app instance

     From a release (`package`, `version`, `service`), a deployment's offer (`deployment`), or an
    uploaded `bundle`. Every app is in an organization, chosen by the release's signed `instanceOrg` (a
    raw bundle: `either`): `standalone` makes a new organization with the instance (its name
    `newOrg.name`, else the instance's), and naming `org` is `400 STANDALONE_INSTANCE`; `org` goes into
    `org`, else the caller's only organization (`400 ORG_REQUIRED` with several, `409 NO_ORGANIZATION`
    with none; `newOrg` is `400 ORG_INSTANCE`); `either` goes into `org`, a new one when `newOrg` asks,
    else the caller's only one, else (none) a new one, `400 ORG_REQUIRED` with several. `grants` say who
    reaches it (#Grant; absent: the organization; empty: the owner alone; the single `access` mode of
    earlier releases is `400 ACCESS_REMOVED`, never read as no grants). `initArgs` go to the app's
    `init` and `metadata` is kept as given (both free-form JSON; `unit` in an instance from a
    deployment's `metadata` is `400 BAD_REQUEST`, the node's mark on the apps a release creates). An
    instance from a deployment past the cap the operator set on it is refused `429 QUOTA_EXCEEDED`
    before its organization or any app is made. Answers once `init` committed; `compute` says whether
    the app has a compute component.

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (AppCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppCreated, Error]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: AppCreateBody,
) -> Response[Union[AppCreated, Error]]:
    """Create an app instance

     From a release (`package`, `version`, `service`), a deployment's offer (`deployment`), or an
    uploaded `bundle`. Every app is in an organization, chosen by the release's signed `instanceOrg` (a
    raw bundle: `either`): `standalone` makes a new organization with the instance (its name
    `newOrg.name`, else the instance's), and naming `org` is `400 STANDALONE_INSTANCE`; `org` goes into
    `org`, else the caller's only organization (`400 ORG_REQUIRED` with several, `409 NO_ORGANIZATION`
    with none; `newOrg` is `400 ORG_INSTANCE`); `either` goes into `org`, a new one when `newOrg` asks,
    else the caller's only one, else (none) a new one, `400 ORG_REQUIRED` with several. `grants` say who
    reaches it (#Grant; absent: the organization; empty: the owner alone; the single `access` mode of
    earlier releases is `400 ACCESS_REMOVED`, never read as no grants). `initArgs` go to the app's
    `init` and `metadata` is kept as given (both free-form JSON; `unit` in an instance from a
    deployment's `metadata` is `400 BAD_REQUEST`, the node's mark on the apps a release creates). An
    instance from a deployment past the cap the operator set on it is refused `429 QUOTA_EXCEEDED`
    before its organization or any app is made. Answers once `init` committed; `compute` says whether
    the app has a compute component.

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (AppCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppCreated, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: AppCreateBody,
) -> Optional[Union[AppCreated, Error]]:
    """Create an app instance

     From a release (`package`, `version`, `service`), a deployment's offer (`deployment`), or an
    uploaded `bundle`. Every app is in an organization, chosen by the release's signed `instanceOrg` (a
    raw bundle: `either`): `standalone` makes a new organization with the instance (its name
    `newOrg.name`, else the instance's), and naming `org` is `400 STANDALONE_INSTANCE`; `org` goes into
    `org`, else the caller's only organization (`400 ORG_REQUIRED` with several, `409 NO_ORGANIZATION`
    with none; `newOrg` is `400 ORG_INSTANCE`); `either` goes into `org`, a new one when `newOrg` asks,
    else the caller's only one, else (none) a new one, `400 ORG_REQUIRED` with several. `grants` say who
    reaches it (#Grant; absent: the organization; empty: the owner alone; the single `access` mode of
    earlier releases is `400 ACCESS_REMOVED`, never read as no grants). `initArgs` go to the app's
    `init` and `metadata` is kept as given (both free-form JSON; `unit` in an instance from a
    deployment's `metadata` is `400 BAD_REQUEST`, the node's mark on the apps a release creates). An
    instance from a deployment past the cap the operator set on it is refused `429 QUOTA_EXCEEDED`
    before its organization or any app is made. Answers once `init` committed; `compute` says whether
    the app has a compute component.

    **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

    Args:
        body (AppCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppCreated, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
