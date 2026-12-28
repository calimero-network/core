from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.difference_decided import DifferenceDecided
from ...models.error import Error
from ...models.ops_digest_difference_body import OpsDigestDifferenceBody
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: OpsDigestDifferenceBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/ops/apps/{app}/digest-difference".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[DifferenceDecided, Error]]:
    if response.status_code == 200:
        response_200 = DifferenceDecided.from_dict(response.json())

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

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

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
) -> Response[Union[DifferenceDecided, Error]]:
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
    body: OpsDigestDifferenceBody,
) -> Response[Union[DifferenceDecided, Error]]:
    """Decide which state was right where an app's replicas differed

     Signed over `<app> / __digest_difference / { group, index, seen, right }`: a sighting of `GET
    /ops/differences` (its `index` and `seen`) and the `digest` of its side that was right, or the
    item's own `seen` with `index` and `right` left out (signed as `null`) where no replica was right.
    Any node takes it. It proves no state and changes no replica: replace the nodes in `replace` with
    `POST /ops/apps/{app}/replicas`. `409 DIFFERENCE_CHANGED`: it is not as it was signed for any more,
    so look again. `409 STILL_IN_GROUP`: that none was right is taken only once the app left the group,
    so restore it from a backup first. `409 RIGHT_SIDE_LEFT`: the app runs on the group and none of its
    voters had that state. `503` while nobody can say who votes.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsDigestDifferenceBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[DifferenceDecided, Error]]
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
    body: OpsDigestDifferenceBody,
) -> Optional[Union[DifferenceDecided, Error]]:
    """Decide which state was right where an app's replicas differed

     Signed over `<app> / __digest_difference / { group, index, seen, right }`: a sighting of `GET
    /ops/differences` (its `index` and `seen`) and the `digest` of its side that was right, or the
    item's own `seen` with `index` and `right` left out (signed as `null`) where no replica was right.
    Any node takes it. It proves no state and changes no replica: replace the nodes in `replace` with
    `POST /ops/apps/{app}/replicas`. `409 DIFFERENCE_CHANGED`: it is not as it was signed for any more,
    so look again. `409 STILL_IN_GROUP`: that none was right is taken only once the app left the group,
    so restore it from a backup first. `409 RIGHT_SIDE_LEFT`: the app runs on the group and none of its
    voters had that state. `503` while nobody can say who votes.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsDigestDifferenceBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[DifferenceDecided, Error]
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
    body: OpsDigestDifferenceBody,
) -> Response[Union[DifferenceDecided, Error]]:
    """Decide which state was right where an app's replicas differed

     Signed over `<app> / __digest_difference / { group, index, seen, right }`: a sighting of `GET
    /ops/differences` (its `index` and `seen`) and the `digest` of its side that was right, or the
    item's own `seen` with `index` and `right` left out (signed as `null`) where no replica was right.
    Any node takes it. It proves no state and changes no replica: replace the nodes in `replace` with
    `POST /ops/apps/{app}/replicas`. `409 DIFFERENCE_CHANGED`: it is not as it was signed for any more,
    so look again. `409 STILL_IN_GROUP`: that none was right is taken only once the app left the group,
    so restore it from a backup first. `409 RIGHT_SIDE_LEFT`: the app runs on the group and none of its
    voters had that state. `503` while nobody can say who votes.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsDigestDifferenceBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[DifferenceDecided, Error]]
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
    body: OpsDigestDifferenceBody,
) -> Optional[Union[DifferenceDecided, Error]]:
    """Decide which state was right where an app's replicas differed

     Signed over `<app> / __digest_difference / { group, index, seen, right }`: a sighting of `GET
    /ops/differences` (its `index` and `seen`) and the `digest` of its side that was right, or the
    item's own `seen` with `index` and `right` left out (signed as `null`) where no replica was right.
    Any node takes it. It proves no state and changes no replica: replace the nodes in `replace` with
    `POST /ops/apps/{app}/replicas`. `409 DIFFERENCE_CHANGED`: it is not as it was signed for any more,
    so look again. `409 STILL_IN_GROUP`: that none was right is taken only once the app left the group,
    so restore it from a backup first. `409 RIGHT_SIDE_LEFT`: the app runs on the group and none of its
    voters had that state. `503` while nobody can say who votes.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsDigestDifferenceBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[DifferenceDecided, Error]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
