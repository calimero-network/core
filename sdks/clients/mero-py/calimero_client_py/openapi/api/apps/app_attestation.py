from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_attestations import AppAttestations
from ...models.error import Error
from ...types import UNSET, Unset
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    *,
    nonce: str,
    hybrid: Union[Unset, bool] = UNSET,
) -> dict[str, Any]:

    params: dict[str, Any] = {}

    params["nonce"] = nonce

    params["hybrid"] = hybrid

    params = {k: v for k, v in params.items() if v is not UNSET and v is not None}

    _kwargs: dict[str, Any] = {
        "method": "get",
        "url": "/apps/{app}/attestation".format(
            app=app,
        ),
        "params": params,
    }

    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppAttestations, Error]]:
    if response.status_code == 200:
        response_200 = AppAttestations.from_dict(response.json())

        return response_200

    if response.status_code == 401:
        response_401 = Error.from_dict(response.json())

        return response_401

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[AppAttestations, Error]]:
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
    nonce: str,
    hybrid: Union[Unset, bool] = UNSET,
) -> Response[Union[AppAttestations, Error]]:
    """Every replica's receipt-key attestation

     Each replica's `/attestation?purpose=receipts` for `nonce` (32 bytes, hex), or why it could not be
    had (`error`), and `cluster`, the cluster id each quote binds (with the replica's `node`): the
    documents are fetched through this node's sealed channel to each replica, which carries
    `hybrid=true` (asked of each replica when this request asks it) beyond reach of the path; still,
    only the quote binds `cluster` and `node`, so the documents' own fields count for nothing. Any other
    query parameter is ignored.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        nonce (str):
        hybrid (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppAttestations, Error]]
    """

    kwargs = _get_kwargs(
        app=app,
        nonce=nonce,
        hybrid=hybrid,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    *,
    client: AuthenticatedClient,
    nonce: str,
    hybrid: Union[Unset, bool] = UNSET,
) -> Optional[Union[AppAttestations, Error]]:
    """Every replica's receipt-key attestation

     Each replica's `/attestation?purpose=receipts` for `nonce` (32 bytes, hex), or why it could not be
    had (`error`), and `cluster`, the cluster id each quote binds (with the replica's `node`): the
    documents are fetched through this node's sealed channel to each replica, which carries
    `hybrid=true` (asked of each replica when this request asks it) beyond reach of the path; still,
    only the quote binds `cluster` and `node`, so the documents' own fields count for nothing. Any other
    query parameter is ignored.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        nonce (str):
        hybrid (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppAttestations, Error]
    """

    return sync_detailed(
        app=app,
        client=client,
        nonce=nonce,
        hybrid=hybrid,
    ).parsed


async def asyncio_detailed(
    app: str,
    *,
    client: AuthenticatedClient,
    nonce: str,
    hybrid: Union[Unset, bool] = UNSET,
) -> Response[Union[AppAttestations, Error]]:
    """Every replica's receipt-key attestation

     Each replica's `/attestation?purpose=receipts` for `nonce` (32 bytes, hex), or why it could not be
    had (`error`), and `cluster`, the cluster id each quote binds (with the replica's `node`): the
    documents are fetched through this node's sealed channel to each replica, which carries
    `hybrid=true` (asked of each replica when this request asks it) beyond reach of the path; still,
    only the quote binds `cluster` and `node`, so the documents' own fields count for nothing. Any other
    query parameter is ignored.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        nonce (str):
        hybrid (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppAttestations, Error]]
    """

    kwargs = _get_kwargs(
        app=app,
        nonce=nonce,
        hybrid=hybrid,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    *,
    client: AuthenticatedClient,
    nonce: str,
    hybrid: Union[Unset, bool] = UNSET,
) -> Optional[Union[AppAttestations, Error]]:
    """Every replica's receipt-key attestation

     Each replica's `/attestation?purpose=receipts` for `nonce` (32 bytes, hex), or why it could not be
    had (`error`), and `cluster`, the cluster id each quote binds (with the replica's `node`): the
    documents are fetched through this node's sealed channel to each replica, which carries
    `hybrid=true` (asked of each replica when this request asks it) beyond reach of the path; still,
    only the quote binds `cluster` and `node`, so the documents' own fields count for nothing. Any other
    query parameter is ignored.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

    Args:
        app (str):
        nonce (str):
        hybrid (Union[Unset, bool]):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppAttestations, Error]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            nonce=nonce,
            hybrid=hybrid,
        )
    ).parsed
