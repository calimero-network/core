from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.account_page_open_app_body import AccountPageOpenAppBody
from ...models.account_request_opened import AccountRequestOpened
from ...models.error import Error
from typing import cast


def _get_kwargs(
    request: str,
    *,
    body: AccountPageOpenAppBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/account/requests/{request}/open".format(
            request=request,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AccountRequestOpened, Error]]:
    if response.status_code == 200:
        response_200 = AccountRequestOpened.from_dict(response.json())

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

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[AccountRequestOpened, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    request: str,
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageOpenAppBody,
) -> Response[Union[AccountRequestOpened, Error]]:
    """Open an app from a session that may

     Signs the person in to the app of a `signIn` account request with no page and no passkey, for a
    session whose passkey approved it (`login/begin { opens }`): `refreshToken` is that session's, with
    its `holderProof` as on `/auth/refresh`, and it is not spent (a superseded one is `401`: refresh
    first). Answers `redirect`, the request's `returnTo` with the app's session sealed to the app's
    `sealKey` in its fragment, as the account page answers, so whoever made the request reads that. The
    app's session is bound to its package and its own holder key and belongs to the same browser
    session: signing out, or removing the passkey, ends both. `403 APP_NOT_APPROVED`: the passkey did
    not approve the package, another publisher signs it, or the passkey was made for another site; the
    app then signs in itself. Any node takes it. The request is used up unless this refuses the session
    first, or it names no sign-in request.

    **Who:** anyone.

    Args:
        request (str):
        body (AccountPageOpenAppBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AccountRequestOpened, Error]]
    """

    kwargs = _get_kwargs(
        request=request,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    request: str,
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageOpenAppBody,
) -> Optional[Union[AccountRequestOpened, Error]]:
    """Open an app from a session that may

     Signs the person in to the app of a `signIn` account request with no page and no passkey, for a
    session whose passkey approved it (`login/begin { opens }`): `refreshToken` is that session's, with
    its `holderProof` as on `/auth/refresh`, and it is not spent (a superseded one is `401`: refresh
    first). Answers `redirect`, the request's `returnTo` with the app's session sealed to the app's
    `sealKey` in its fragment, as the account page answers, so whoever made the request reads that. The
    app's session is bound to its package and its own holder key and belongs to the same browser
    session: signing out, or removing the passkey, ends both. `403 APP_NOT_APPROVED`: the passkey did
    not approve the package, another publisher signs it, or the passkey was made for another site; the
    app then signs in itself. Any node takes it. The request is used up unless this refuses the session
    first, or it names no sign-in request.

    **Who:** anyone.

    Args:
        request (str):
        body (AccountPageOpenAppBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AccountRequestOpened, Error]
    """

    return sync_detailed(
        request=request,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    request: str,
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageOpenAppBody,
) -> Response[Union[AccountRequestOpened, Error]]:
    """Open an app from a session that may

     Signs the person in to the app of a `signIn` account request with no page and no passkey, for a
    session whose passkey approved it (`login/begin { opens }`): `refreshToken` is that session's, with
    its `holderProof` as on `/auth/refresh`, and it is not spent (a superseded one is `401`: refresh
    first). Answers `redirect`, the request's `returnTo` with the app's session sealed to the app's
    `sealKey` in its fragment, as the account page answers, so whoever made the request reads that. The
    app's session is bound to its package and its own holder key and belongs to the same browser
    session: signing out, or removing the passkey, ends both. `403 APP_NOT_APPROVED`: the passkey did
    not approve the package, another publisher signs it, or the passkey was made for another site; the
    app then signs in itself. Any node takes it. The request is used up unless this refuses the session
    first, or it names no sign-in request.

    **Who:** anyone.

    Args:
        request (str):
        body (AccountPageOpenAppBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AccountRequestOpened, Error]]
    """

    kwargs = _get_kwargs(
        request=request,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    request: str,
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageOpenAppBody,
) -> Optional[Union[AccountRequestOpened, Error]]:
    """Open an app from a session that may

     Signs the person in to the app of a `signIn` account request with no page and no passkey, for a
    session whose passkey approved it (`login/begin { opens }`): `refreshToken` is that session's, with
    its `holderProof` as on `/auth/refresh`, and it is not spent (a superseded one is `401`: refresh
    first). Answers `redirect`, the request's `returnTo` with the app's session sealed to the app's
    `sealKey` in its fragment, as the account page answers, so whoever made the request reads that. The
    app's session is bound to its package and its own holder key and belongs to the same browser
    session: signing out, or removing the passkey, ends both. `403 APP_NOT_APPROVED`: the passkey did
    not approve the package, another publisher signs it, or the passkey was made for another site; the
    app then signs in itself. Any node takes it. The request is used up unless this refuses the session
    first, or it names no sign-in request.

    **Who:** anyone.

    Args:
        request (str):
        body (AccountPageOpenAppBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AccountRequestOpened, Error]
    """

    return (
        await asyncio_detailed(
            request=request,
            client=client,
            body=body,
        )
    ).parsed
