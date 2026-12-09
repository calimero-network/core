from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.bytes_egress_set_body import BytesEgressSetBody
from ...models.error import Error
from ...models.logged import Logged
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: BytesEgressSetBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/egress/bytes".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, Logged]]:
    if response.status_code == 200:
        response_200 = Logged.from_dict(response.json())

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

    if response.status_code == 412:
        response_412 = Error.from_dict(response.json())

        return response_412

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, Logged]]:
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
    body: BytesEgressSetBody,
) -> Response[Union[Error, Logged]]:
    r"""Allow or stop public file links for an app

     \"Allow public file links\": whether a view's stream may go to a caller outside the instance, one
    neither the owner, a member of its organization nor admitted by its grants (an account its `team`,
    `account` or `anyone` grant reaches, a `site` session): off on every new install, even when the
    release declares `bytes.egress`; while off or undeclared such a stream is `404`, and the streams of
    callers inside are never affected, logged or limited. The app's owner or an admin of its
    organization, with a passkey over `{ on }` either way (`412` first; the retry's body adds
    `confirm`). Turning it on for a release that does not declare it is `409 BYTES_EGRESS_NOT_DECLARED`.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (BytesEgressSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, Logged]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    body: BytesEgressSetBody,
) -> Optional[Union[Error, Logged]]:
    r"""Allow or stop public file links for an app

     \"Allow public file links\": whether a view's stream may go to a caller outside the instance, one
    neither the owner, a member of its organization nor admitted by its grants (an account its `team`,
    `account` or `anyone` grant reaches, a `site` session): off on every new install, even when the
    release declares `bytes.egress`; while off or undeclared such a stream is `404`, and the streams of
    callers inside are never affected, logged or limited. The app's owner or an admin of its
    organization, with a passkey over `{ on }` either way (`412` first; the retry's body adds
    `confirm`). Turning it on for a release that does not declare it is `409 BYTES_EGRESS_NOT_DECLARED`.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (BytesEgressSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, Logged]
    """

    return sync_detailed(
        app=app,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    body: BytesEgressSetBody,
) -> Response[Union[Error, Logged]]:
    r"""Allow or stop public file links for an app

     \"Allow public file links\": whether a view's stream may go to a caller outside the instance, one
    neither the owner, a member of its organization nor admitted by its grants (an account its `team`,
    `account` or `anyone` grant reaches, a `site` session): off on every new install, even when the
    release declares `bytes.egress`; while off or undeclared such a stream is `404`, and the streams of
    callers inside are never affected, logged or limited. The app's owner or an admin of its
    organization, with a passkey over `{ on }` either way (`412` first; the retry's body adds
    `confirm`). Turning it on for a release that does not declare it is `409 BYTES_EGRESS_NOT_DECLARED`.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (BytesEgressSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, Logged]]
    """

    kwargs = _get_kwargs(
        app=app,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    body: BytesEgressSetBody,
) -> Optional[Union[Error, Logged]]:
    r"""Allow or stop public file links for an app

     \"Allow public file links\": whether a view's stream may go to a caller outside the instance, one
    neither the owner, a member of its organization nor admitted by its grants (an account its `team`,
    `account` or `anyone` grant reaches, a `site` session): off on every new install, even when the
    release declares `bytes.egress`; while off or undeclared such a stream is `404`, and the streams of
    callers inside are never affected, logged or limited. The app's owner or an admin of its
    organization, with a passkey over `{ on }` either way (`412` first; the retry's body adds
    `confirm`). Turning it on for a release that does not declare it is `409 BYTES_EGRESS_NOT_DECLARED`.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (BytesEgressSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, Logged]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
