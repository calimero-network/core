from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.ops_drain_node_response_200 import OpsDrainNodeResponse200
from ...models.proof_only import ProofOnly
from typing import cast


def _get_kwargs(
    id: str,
    *,
    body: ProofOnly,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/ops/nodes/{id}/drain".format(
            id=id,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, OpsDrainNodeResponse200]]:
    if response.status_code == 200:
        response_200 = OpsDrainNodeResponse200.from_dict(response.json())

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

    if response.status_code == 428:
        response_428 = Error.from_dict(response.json())

        return response_428

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, OpsDrainNodeResponse200]]:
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
) -> Response[Union[Error, OpsDrainNodeResponse200]]:
    """Drain a node before its apps move

     Marks a node that apps still keep replicas on as on its way out, to leave the cluster fewer than 3
    replica nodes: nothing new is placed on it, tenant and session groups move their votes off it, and
    an app may be moved onto the nodes that stay, however few. Nothing is removed: move the apps, then
    `DELETE /ops/nodes/{id}`, which refuses as ever while an app is on the node. Signed as the removal
    is, over `cluster / __remove_node / { id }`, without spending it. Refused `400` where no other
    replica node stays, `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.19. Again: changes nothing.
    Registering the node again ends the drain.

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
        Response[Union[Error, OpsDrainNodeResponse200]]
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
) -> Optional[Union[Error, OpsDrainNodeResponse200]]:
    """Drain a node before its apps move

     Marks a node that apps still keep replicas on as on its way out, to leave the cluster fewer than 3
    replica nodes: nothing new is placed on it, tenant and session groups move their votes off it, and
    an app may be moved onto the nodes that stay, however few. Nothing is removed: move the apps, then
    `DELETE /ops/nodes/{id}`, which refuses as ever while an app is on the node. Signed as the removal
    is, over `cluster / __remove_node / { id }`, without spending it. Refused `400` where no other
    replica node stays, `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.19. Again: changes nothing.
    Registering the node again ends the drain.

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
        Union[Error, OpsDrainNodeResponse200]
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
) -> Response[Union[Error, OpsDrainNodeResponse200]]:
    """Drain a node before its apps move

     Marks a node that apps still keep replicas on as on its way out, to leave the cluster fewer than 3
    replica nodes: nothing new is placed on it, tenant and session groups move their votes off it, and
    an app may be moved onto the nodes that stay, however few. Nothing is removed: move the apps, then
    `DELETE /ops/nodes/{id}`, which refuses as ever while an app is on the node. Signed as the removal
    is, over `cluster / __remove_node / { id }`, without spending it. Refused `400` where no other
    replica node stays, `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.19. Again: changes nothing.
    Registering the node again ends the drain.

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
        Response[Union[Error, OpsDrainNodeResponse200]]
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
) -> Optional[Union[Error, OpsDrainNodeResponse200]]:
    """Drain a node before its apps move

     Marks a node that apps still keep replicas on as on its way out, to leave the cluster fewer than 3
    replica nodes: nothing new is placed on it, tenant and session groups move their votes off it, and
    an app may be moved onto the nodes that stay, however few. Nothing is removed: move the apps, then
    `DELETE /ops/nodes/{id}`, which refuses as ever while an app is on the node. Signed as the removal
    is, over `cluster / __remove_node / { id }`, without spending it. Refused `400` where no other
    replica node stays, `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.19. Again: changes nothing.
    Registering the node again ends the drain.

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
        Union[Error, OpsDrainNodeResponse200]
    """

    return (
        await asyncio_detailed(
            id=id,
            client=client,
            body=body,
        )
    ).parsed
