from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.invite_redeemed import InviteRedeemed
from typing import cast


def _get_kwargs(
    token: str,
) -> dict[str, Any]:

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/invites/{token}/redeem".format(
            token=token,
        ),
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, InviteRedeemed]]:
    if response.status_code == 200:
        response_200 = InviteRedeemed.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, InviteRedeemed]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    token: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, InviteRedeemed]]:
    """Join with an invite

     No passkey prompt: the node signs the redemption with the token's key. Answers the organization
    joined; for an instance invite, the instance (`app`) and its organization, and `member`: whether the
    redeemer was named as a member of it (else a guest, never made a member). An instance invite always
    names a member of its organization; anyone else is refused `409 GUESTS_NOT_ALLOWED` unless the
    instance's release says `guests: allowed` and its organization's `allowGuests` is on, judged as the
    redemption applies.

    **Who:** a passkey session (an API key is refused).

    Args:
        token (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, InviteRedeemed]]
    """

    kwargs = _get_kwargs(
        token=token,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    token: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, InviteRedeemed]]:
    """Join with an invite

     No passkey prompt: the node signs the redemption with the token's key. Answers the organization
    joined; for an instance invite, the instance (`app`) and its organization, and `member`: whether the
    redeemer was named as a member of it (else a guest, never made a member). An instance invite always
    names a member of its organization; anyone else is refused `409 GUESTS_NOT_ALLOWED` unless the
    instance's release says `guests: allowed` and its organization's `allowGuests` is on, judged as the
    redemption applies.

    **Who:** a passkey session (an API key is refused).

    Args:
        token (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, InviteRedeemed]
    """

    return sync_detailed(
        token=token,
        client=client,
    ).parsed


async def asyncio_detailed(
    token: str,
    *,
    client: AuthenticatedClient,
) -> Response[Union[Error, InviteRedeemed]]:
    """Join with an invite

     No passkey prompt: the node signs the redemption with the token's key. Answers the organization
    joined; for an instance invite, the instance (`app`) and its organization, and `member`: whether the
    redeemer was named as a member of it (else a guest, never made a member). An instance invite always
    names a member of its organization; anyone else is refused `409 GUESTS_NOT_ALLOWED` unless the
    instance's release says `guests: allowed` and its organization's `allowGuests` is on, judged as the
    redemption applies.

    **Who:** a passkey session (an API key is refused).

    Args:
        token (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, InviteRedeemed]]
    """

    kwargs = _get_kwargs(
        token=token,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    token: str,
    *,
    client: AuthenticatedClient,
) -> Optional[Union[Error, InviteRedeemed]]:
    """Join with an invite

     No passkey prompt: the node signs the redemption with the token's key. Answers the organization
    joined; for an instance invite, the instance (`app`) and its organization, and `member`: whether the
    redeemer was named as a member of it (else a guest, never made a member). An instance invite always
    names a member of its organization; anyone else is refused `409 GUESTS_NOT_ALLOWED` unless the
    instance's release says `guests: allowed` and its organization's `allowGuests` is on, judged as the
    redemption applies.

    **Who:** a passkey session (an API key is refused).

    Args:
        token (str):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, InviteRedeemed]
    """

    return (
        await asyncio_detailed(
            token=token,
            client=client,
        )
    ).parsed
