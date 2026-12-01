from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.node_removed import NodeRemoved
from ...models.proof_only import ProofOnly
from typing import cast


def _get_kwargs(
    id: str,
    *,
    body: ProofOnly,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "delete",
        "url": "/ops/nodes/{id}".format(
            id=id,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, NodeRemoved]]:
    if response.status_code == 200:
        response_200 = NodeRemoved.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 428:
        response_428 = Error.from_dict(response.json())

        return response_428

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, NodeRemoved]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    id: str,
    *,
    client: AuthenticatedClient,
    body: ProofOnly,
) -> Response[Union[Error, NodeRemoved]]:
    """Remove a node

     One no app keeps a replica on; the system leader (elsewhere `421 NOT_LEADER`); signed over
    `__remove_node / { id }`. `503 UNAVAILABLE` while a tenant or session group still votes on the node
    or is led by it: from cluster version `1.0.0-rc.41` (`placedSystemGroups`) the first such answer
    drains the node (on the same signature, unspent) and each group's leader moves its vote off it;
    below it, the wait is for the groups to follow the system voters. Nothing is removed meanwhile, and
    the same signed request succeeds once no group needs the node, within a reconcile or two.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (ProofOnly): What an operator decision that names nothing in its body may carry: none
            at first, the operator's proof after the `428`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, NodeRemoved]]
    """

    kwargs = _get_kwargs(
        id=id,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    id: str,
    *,
    client: AuthenticatedClient,
    body: ProofOnly,
) -> Optional[Union[Error, NodeRemoved]]:
    """Remove a node

     One no app keeps a replica on; the system leader (elsewhere `421 NOT_LEADER`); signed over
    `__remove_node / { id }`. `503 UNAVAILABLE` while a tenant or session group still votes on the node
    or is led by it: from cluster version `1.0.0-rc.41` (`placedSystemGroups`) the first such answer
    drains the node (on the same signature, unspent) and each group's leader moves its vote off it;
    below it, the wait is for the groups to follow the system voters. Nothing is removed meanwhile, and
    the same signed request succeeds once no group needs the node, within a reconcile or two.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (ProofOnly): What an operator decision that names nothing in its body may carry: none
            at first, the operator's proof after the `428`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, NodeRemoved]
    """

    return sync_detailed(
        id=id,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    id: str,
    *,
    client: AuthenticatedClient,
    body: ProofOnly,
) -> Response[Union[Error, NodeRemoved]]:
    """Remove a node

     One no app keeps a replica on; the system leader (elsewhere `421 NOT_LEADER`); signed over
    `__remove_node / { id }`. `503 UNAVAILABLE` while a tenant or session group still votes on the node
    or is led by it: from cluster version `1.0.0-rc.41` (`placedSystemGroups`) the first such answer
    drains the node (on the same signature, unspent) and each group's leader moves its vote off it;
    below it, the wait is for the groups to follow the system voters. Nothing is removed meanwhile, and
    the same signed request succeeds once no group needs the node, within a reconcile or two.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (ProofOnly): What an operator decision that names nothing in its body may carry: none
            at first, the operator's proof after the `428`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, NodeRemoved]]
    """

    kwargs = _get_kwargs(
        id=id,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    id: str,
    *,
    client: AuthenticatedClient,
    body: ProofOnly,
) -> Optional[Union[Error, NodeRemoved]]:
    """Remove a node

     One no app keeps a replica on; the system leader (elsewhere `421 NOT_LEADER`); signed over
    `__remove_node / { id }`. `503 UNAVAILABLE` while a tenant or session group still votes on the node
    or is led by it: from cluster version `1.0.0-rc.41` (`placedSystemGroups`) the first such answer
    drains the node (on the same signature, unspent) and each group's leader moves its vote off it;
    below it, the wait is for the groups to follow the system voters. Nothing is removed meanwhile, and
    the same signed request succeeds once no group needs the node, within a reconcile or two.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        id (str):
        body (ProofOnly): What an operator decision that names nothing in its body may carry: none
            at first, the operator's proof after the `428`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, NodeRemoved]
    """

    return (
        await asyncio_detailed(
            id=id,
            client=client,
            body=body,
        )
    ).parsed
