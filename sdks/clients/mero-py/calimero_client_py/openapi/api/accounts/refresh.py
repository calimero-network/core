from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.refresh_body import RefreshBody
from ...models.session import Session
from typing import cast


def _get_kwargs(
    *,
    body: RefreshBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/auth/refresh",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, Session]]:
    if response.status_code == 200:
        response_200 = Session.from_dict(response.json())

        return response_200

    if response.status_code == 400:
        response_400 = Error.from_dict(response.json())

        return response_400

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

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
) -> Response[Union[Error, Session]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: Union[AuthenticatedClient, Client],
    body: RefreshBody,
) -> Response[Union[Error, Session]]:
    r"""Refresh a session

     A new session and the refresh token to use next (the same one until it is an hour old). A reused,
    superseded token ends the sessions it opened. A token bound to a holder key needs `holderProof`:
    `signature` (base64url, the 64-byte `r ‖ s` of ECDSA P-256 with SHA-256) by that key over
    `\"calimero.refresh-holder.v1\0\" ‖ b64url(SHA-256(refreshToken)) ‖ \"\0\" ‖ at ‖ \"\0\"`, `at`
    being Unix seconds within 120 of the node's clock; `401 HOLDER_PROOF_REQUIRED` without it, `401
    BAD_HOLDER_PROOF` when it does not verify. Neither spends the token. A superseded token bound to a
    holder key ends its sessions only with that key's `holderProof` for it, so a copy without one is
    refused the same way and ends nothing. `opens` keeps only the packages it names of those the session
    may open (`login/begin { opens }`), for good; absent, all of them.

    **Who:** anyone.

    Args:
        body (RefreshBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, Session]]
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
    body: RefreshBody,
) -> Optional[Union[Error, Session]]:
    r"""Refresh a session

     A new session and the refresh token to use next (the same one until it is an hour old). A reused,
    superseded token ends the sessions it opened. A token bound to a holder key needs `holderProof`:
    `signature` (base64url, the 64-byte `r ‖ s` of ECDSA P-256 with SHA-256) by that key over
    `\"calimero.refresh-holder.v1\0\" ‖ b64url(SHA-256(refreshToken)) ‖ \"\0\" ‖ at ‖ \"\0\"`, `at`
    being Unix seconds within 120 of the node's clock; `401 HOLDER_PROOF_REQUIRED` without it, `401
    BAD_HOLDER_PROOF` when it does not verify. Neither spends the token. A superseded token bound to a
    holder key ends its sessions only with that key's `holderProof` for it, so a copy without one is
    refused the same way and ends nothing. `opens` keeps only the packages it names of those the session
    may open (`login/begin { opens }`), for good; absent, all of them.

    **Who:** anyone.

    Args:
        body (RefreshBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, Session]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: Union[AuthenticatedClient, Client],
    body: RefreshBody,
) -> Response[Union[Error, Session]]:
    r"""Refresh a session

     A new session and the refresh token to use next (the same one until it is an hour old). A reused,
    superseded token ends the sessions it opened. A token bound to a holder key needs `holderProof`:
    `signature` (base64url, the 64-byte `r ‖ s` of ECDSA P-256 with SHA-256) by that key over
    `\"calimero.refresh-holder.v1\0\" ‖ b64url(SHA-256(refreshToken)) ‖ \"\0\" ‖ at ‖ \"\0\"`, `at`
    being Unix seconds within 120 of the node's clock; `401 HOLDER_PROOF_REQUIRED` without it, `401
    BAD_HOLDER_PROOF` when it does not verify. Neither spends the token. A superseded token bound to a
    holder key ends its sessions only with that key's `holderProof` for it, so a copy without one is
    refused the same way and ends nothing. `opens` keeps only the packages it names of those the session
    may open (`login/begin { opens }`), for good; absent, all of them.

    **Who:** anyone.

    Args:
        body (RefreshBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, Session]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: Union[AuthenticatedClient, Client],
    body: RefreshBody,
) -> Optional[Union[Error, Session]]:
    r"""Refresh a session

     A new session and the refresh token to use next (the same one until it is an hour old). A reused,
    superseded token ends the sessions it opened. A token bound to a holder key needs `holderProof`:
    `signature` (base64url, the 64-byte `r ‖ s` of ECDSA P-256 with SHA-256) by that key over
    `\"calimero.refresh-holder.v1\0\" ‖ b64url(SHA-256(refreshToken)) ‖ \"\0\" ‖ at ‖ \"\0\"`, `at`
    being Unix seconds within 120 of the node's clock; `401 HOLDER_PROOF_REQUIRED` without it, `401
    BAD_HOLDER_PROOF` when it does not verify. Neither spends the token. A superseded token bound to a
    holder key ends its sessions only with that key's `holderProof` for it, so a copy without one is
    refused the same way and ends nothing. `opens` keeps only the packages it names of those the session
    may open (`login/begin { opens }`), for good; absent, all of them.

    **Who:** anyone.

    Args:
        body (RefreshBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, Session]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
