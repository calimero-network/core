from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.account_page_create_body import AccountPageCreateBody
from ...models.account_request_made import AccountRequestMade
from ...models.error import Error
from typing import cast


def _get_kwargs(
    *,
    body: AccountPageCreateBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/account/requests",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AccountRequestMade, Error]]:
    if response.status_code == 200:
        response_200 = AccountRequestMade.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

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

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[AccountRequestMade, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageCreateBody,
) -> Response[Union[AccountRequestMade, Error]]:
    """Send a person to the account page

     An app's page, with no session, asks the node to sign its user up (`signUp`) or in (`signIn`) on the
    node's own account page (`url`, at `/account/{request}`), where the passkey is made or used under
    the cluster's rp-id and held to no site, so it also approves on the consent page. `returnTo` must be
    an origin the cluster serves `package` on (its package or deployment host, a served custom domain)
    or one registered for it: no other site collects the session, an origin its manifest merely names
    included (`400 RETURN_TO_NOT_ALLOWED`). `holderKey` (base64url of an uncompressed P-256 point, the
    app's non-extractable key) binds the session the page opens, which is bound to `package` (and to
    `returnTo`'s origin when it is a registered one), as a sign-in on the app's own page is. `sealKey`
    (the same shape, a one-time key) is what the page seals the answer to: it sends the person to
    `returnTo#state={requestId}&box={sealed}`, where `sealed` is `base64url(epk ‖ iv ‖ ciphertext)` of
    `{ v: 1, accountId, sessionToken, expiresAt, refreshToken, nodeUrl, nodes, package, mode }`, ECDH
    P-256, HKDF-SHA256 (empty salt, info `calimero.account-page.v1`), AES-256-GCM with the request id as
    additional data; a cancel sends `returnTo#state={requestId}&cancelled=1`. A sign-up is judged by the
    cluster's sign-up policy (with `invite`) and this node's pace of sign-ups first (`403
    SIGN_UP_REFUSED`, `429 RATE_LIMITED`); `name` is the account's name the page starts with.
    `deployment` is the deployment the page comes through: on a deployment's host, that deployment (one
    named must be it); elsewhere one that offers `package` (`400 DEPLOYMENT_NOT_FOR_PACKAGE`). `opens`
    names the packages the session may open, as on `login/begin`. The request lives 10 minutes in this
    node's memory and is used once. 64 KiB at most.

    **Who:** anyone.

    Args:
        body (AccountPageCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AccountRequestMade, Error]]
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
    client: Union[AuthenticatedClient, Client],
    body: AccountPageCreateBody,
) -> Optional[Union[AccountRequestMade, Error]]:
    """Send a person to the account page

     An app's page, with no session, asks the node to sign its user up (`signUp`) or in (`signIn`) on the
    node's own account page (`url`, at `/account/{request}`), where the passkey is made or used under
    the cluster's rp-id and held to no site, so it also approves on the consent page. `returnTo` must be
    an origin the cluster serves `package` on (its package or deployment host, a served custom domain)
    or one registered for it: no other site collects the session, an origin its manifest merely names
    included (`400 RETURN_TO_NOT_ALLOWED`). `holderKey` (base64url of an uncompressed P-256 point, the
    app's non-extractable key) binds the session the page opens, which is bound to `package` (and to
    `returnTo`'s origin when it is a registered one), as a sign-in on the app's own page is. `sealKey`
    (the same shape, a one-time key) is what the page seals the answer to: it sends the person to
    `returnTo#state={requestId}&box={sealed}`, where `sealed` is `base64url(epk ‖ iv ‖ ciphertext)` of
    `{ v: 1, accountId, sessionToken, expiresAt, refreshToken, nodeUrl, nodes, package, mode }`, ECDH
    P-256, HKDF-SHA256 (empty salt, info `calimero.account-page.v1`), AES-256-GCM with the request id as
    additional data; a cancel sends `returnTo#state={requestId}&cancelled=1`. A sign-up is judged by the
    cluster's sign-up policy (with `invite`) and this node's pace of sign-ups first (`403
    SIGN_UP_REFUSED`, `429 RATE_LIMITED`); `name` is the account's name the page starts with.
    `deployment` is the deployment the page comes through: on a deployment's host, that deployment (one
    named must be it); elsewhere one that offers `package` (`400 DEPLOYMENT_NOT_FOR_PACKAGE`). `opens`
    names the packages the session may open, as on `login/begin`. The request lives 10 minutes in this
    node's memory and is used once. 64 KiB at most.

    **Who:** anyone.

    Args:
        body (AccountPageCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AccountRequestMade, Error]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageCreateBody,
) -> Response[Union[AccountRequestMade, Error]]:
    """Send a person to the account page

     An app's page, with no session, asks the node to sign its user up (`signUp`) or in (`signIn`) on the
    node's own account page (`url`, at `/account/{request}`), where the passkey is made or used under
    the cluster's rp-id and held to no site, so it also approves on the consent page. `returnTo` must be
    an origin the cluster serves `package` on (its package or deployment host, a served custom domain)
    or one registered for it: no other site collects the session, an origin its manifest merely names
    included (`400 RETURN_TO_NOT_ALLOWED`). `holderKey` (base64url of an uncompressed P-256 point, the
    app's non-extractable key) binds the session the page opens, which is bound to `package` (and to
    `returnTo`'s origin when it is a registered one), as a sign-in on the app's own page is. `sealKey`
    (the same shape, a one-time key) is what the page seals the answer to: it sends the person to
    `returnTo#state={requestId}&box={sealed}`, where `sealed` is `base64url(epk ‖ iv ‖ ciphertext)` of
    `{ v: 1, accountId, sessionToken, expiresAt, refreshToken, nodeUrl, nodes, package, mode }`, ECDH
    P-256, HKDF-SHA256 (empty salt, info `calimero.account-page.v1`), AES-256-GCM with the request id as
    additional data; a cancel sends `returnTo#state={requestId}&cancelled=1`. A sign-up is judged by the
    cluster's sign-up policy (with `invite`) and this node's pace of sign-ups first (`403
    SIGN_UP_REFUSED`, `429 RATE_LIMITED`); `name` is the account's name the page starts with.
    `deployment` is the deployment the page comes through: on a deployment's host, that deployment (one
    named must be it); elsewhere one that offers `package` (`400 DEPLOYMENT_NOT_FOR_PACKAGE`). `opens`
    names the packages the session may open, as on `login/begin`. The request lives 10 minutes in this
    node's memory and is used once. 64 KiB at most.

    **Who:** anyone.

    Args:
        body (AccountPageCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AccountRequestMade, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: Union[AuthenticatedClient, Client],
    body: AccountPageCreateBody,
) -> Optional[Union[AccountRequestMade, Error]]:
    """Send a person to the account page

     An app's page, with no session, asks the node to sign its user up (`signUp`) or in (`signIn`) on the
    node's own account page (`url`, at `/account/{request}`), where the passkey is made or used under
    the cluster's rp-id and held to no site, so it also approves on the consent page. `returnTo` must be
    an origin the cluster serves `package` on (its package or deployment host, a served custom domain)
    or one registered for it: no other site collects the session, an origin its manifest merely names
    included (`400 RETURN_TO_NOT_ALLOWED`). `holderKey` (base64url of an uncompressed P-256 point, the
    app's non-extractable key) binds the session the page opens, which is bound to `package` (and to
    `returnTo`'s origin when it is a registered one), as a sign-in on the app's own page is. `sealKey`
    (the same shape, a one-time key) is what the page seals the answer to: it sends the person to
    `returnTo#state={requestId}&box={sealed}`, where `sealed` is `base64url(epk ‖ iv ‖ ciphertext)` of
    `{ v: 1, accountId, sessionToken, expiresAt, refreshToken, nodeUrl, nodes, package, mode }`, ECDH
    P-256, HKDF-SHA256 (empty salt, info `calimero.account-page.v1`), AES-256-GCM with the request id as
    additional data; a cancel sends `returnTo#state={requestId}&cancelled=1`. A sign-up is judged by the
    cluster's sign-up policy (with `invite`) and this node's pace of sign-ups first (`403
    SIGN_UP_REFUSED`, `429 RATE_LIMITED`); `name` is the account's name the page starts with.
    `deployment` is the deployment the page comes through: on a deployment's host, that deployment (one
    named must be it); elsewhere one that offers `package` (`400 DEPLOYMENT_NOT_FOR_PACKAGE`). `opens`
    names the packages the session may open, as on `login/begin`. The request lives 10 minutes in this
    node's memory and is used once. 64 KiB at most.

    **Who:** anyone.

    Args:
        body (AccountPageCreateBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AccountRequestMade, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
