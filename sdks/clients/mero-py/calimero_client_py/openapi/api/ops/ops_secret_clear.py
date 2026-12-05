from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.operator_secret_change import OperatorSecretChange
from ...models.operator_secret_cleared import OperatorSecretCleared
from typing import cast


def _get_kwargs(
    name: str,
    *,
    body: OperatorSecretChange,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "delete",
        "url": "/ops/secrets/{name}".format(
            name=name,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, OperatorSecretCleared]]:
    if response.status_code == 200:
        response_200 = OperatorSecretCleared.from_dict(response.json())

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

    if response.status_code == 428:
        response_428 = Error.from_dict(response.json())

        return response_428

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, OperatorSecretCleared]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
    body: OperatorSecretChange,
) -> Response[Union[Error, OperatorSecretCleared]]:
    """Remove an operator's secret

     Its instances fall back to this node's operator values. Signed over `cluster /
    __clear_operator_secret / { name, version }`, the body carrying `version` beside `operatorProof` as
    for a set; `404` when the operator holds none of that name.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OperatorSecretChange): A change of the operator's secrets that names nothing else:
            none at first, then the operator's proof and the `version` the `428` named (its
            `args.version`).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretCleared]]
    """

    kwargs = _get_kwargs(
        name=name,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    name: str,
    *,
    client: AuthenticatedClient,
    body: OperatorSecretChange,
) -> Optional[Union[Error, OperatorSecretCleared]]:
    """Remove an operator's secret

     Its instances fall back to this node's operator values. Signed over `cluster /
    __clear_operator_secret / { name, version }`, the body carrying `version` beside `operatorProof` as
    for a set; `404` when the operator holds none of that name.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OperatorSecretChange): A change of the operator's secrets that names nothing else:
            none at first, then the operator's proof and the `version` the `428` named (its
            `args.version`).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretCleared]
    """

    return sync_detailed(
        name=name,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    name: str,
    *,
    client: AuthenticatedClient,
    body: OperatorSecretChange,
) -> Response[Union[Error, OperatorSecretCleared]]:
    """Remove an operator's secret

     Its instances fall back to this node's operator values. Signed over `cluster /
    __clear_operator_secret / { name, version }`, the body carrying `version` beside `operatorProof` as
    for a set; `404` when the operator holds none of that name.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OperatorSecretChange): A change of the operator's secrets that names nothing else:
            none at first, then the operator's proof and the `version` the `428` named (its
            `args.version`).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretCleared]]
    """

    kwargs = _get_kwargs(
        name=name,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    name: str,
    *,
    client: AuthenticatedClient,
    body: OperatorSecretChange,
) -> Optional[Union[Error, OperatorSecretCleared]]:
    """Remove an operator's secret

     Its instances fall back to this node's operator values. Signed over `cluster /
    __clear_operator_secret / { name, version }`, the body carrying `version` beside `operatorProof` as
    for a set; `404` when the operator holds none of that name.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OperatorSecretChange): A change of the operator's secrets that names nothing else:
            none at first, then the operator's proof and the `version` the `428` named (its
            `args.version`).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretCleared]
    """

    return (
        await asyncio_detailed(
            name=name,
            client=client,
            body=body,
        )
    ).parsed
