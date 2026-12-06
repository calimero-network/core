from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.operator_secret_view import OperatorSecretView
from ...models.ops_secret_set_body import OpsSecretSetBody
from typing import cast


def _get_kwargs(
    name: str,
    *,
    body: OpsSecretSetBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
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
) -> Optional[Union[Error, OperatorSecretView]]:
    if response.status_code == 200:
        response_200 = OperatorSecretView.from_dict(response.json())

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

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, OperatorSecretView]]:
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
    body: OpsSecretSetBody,
) -> Response[Union[Error, OperatorSecretView]]:
    """Set an operator's secret

     A value for every instance it grants whose release declares the name, runs a package in `packages`
    signed by one of `signers`, and binds it to one of `hosts`; an instance's own value and its
    deployment's come first. Setting it again keeps its grants. Signed over `cluster /
    __set_operator_secret / { name, fingerprint, digest, packages, signers, hosts, version }`, never the
    value; `version` is the operator's secrets' change count plus one, which the `428` names
    (`args.version`); the signed request sends it back as `version` beside `operatorProof` (`400`
    without it), and one another change outdated is refused `409 OPERATOR_SECRET_VERSION` before its
    signature is judged. `400 BAD_SECRET` for a name outside A-Z, 0-9 and `_` or a value outside 1 to
    4,096 bytes; `400 REJECTED` for `packages`, `signers` (`did:key` of an Ed25519 key) or `hosts`
    (lowercase, no port, at most 253 bytes) not each 1 to 16; at most 16 secrets (`429 QUOTA_EXCEEDED`);
    `limits` sets its monthly ceiling per grantee (#SecretLimits; none: no ceiling, which an operator
    granting a paid credential should not leave), signed as `limits` beside the rest when given, `400
    REJECTED` when malformed, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OpsSecretSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretView]]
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
    body: OpsSecretSetBody,
) -> Optional[Union[Error, OperatorSecretView]]:
    """Set an operator's secret

     A value for every instance it grants whose release declares the name, runs a package in `packages`
    signed by one of `signers`, and binds it to one of `hosts`; an instance's own value and its
    deployment's come first. Setting it again keeps its grants. Signed over `cluster /
    __set_operator_secret / { name, fingerprint, digest, packages, signers, hosts, version }`, never the
    value; `version` is the operator's secrets' change count plus one, which the `428` names
    (`args.version`); the signed request sends it back as `version` beside `operatorProof` (`400`
    without it), and one another change outdated is refused `409 OPERATOR_SECRET_VERSION` before its
    signature is judged. `400 BAD_SECRET` for a name outside A-Z, 0-9 and `_` or a value outside 1 to
    4,096 bytes; `400 REJECTED` for `packages`, `signers` (`did:key` of an Ed25519 key) or `hosts`
    (lowercase, no port, at most 253 bytes) not each 1 to 16; at most 16 secrets (`429 QUOTA_EXCEEDED`);
    `limits` sets its monthly ceiling per grantee (#SecretLimits; none: no ceiling, which an operator
    granting a paid credential should not leave), signed as `limits` beside the rest when given, `400
    REJECTED` when malformed, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OpsSecretSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretView]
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
    body: OpsSecretSetBody,
) -> Response[Union[Error, OperatorSecretView]]:
    """Set an operator's secret

     A value for every instance it grants whose release declares the name, runs a package in `packages`
    signed by one of `signers`, and binds it to one of `hosts`; an instance's own value and its
    deployment's come first. Setting it again keeps its grants. Signed over `cluster /
    __set_operator_secret / { name, fingerprint, digest, packages, signers, hosts, version }`, never the
    value; `version` is the operator's secrets' change count plus one, which the `428` names
    (`args.version`); the signed request sends it back as `version` beside `operatorProof` (`400`
    without it), and one another change outdated is refused `409 OPERATOR_SECRET_VERSION` before its
    signature is judged. `400 BAD_SECRET` for a name outside A-Z, 0-9 and `_` or a value outside 1 to
    4,096 bytes; `400 REJECTED` for `packages`, `signers` (`did:key` of an Ed25519 key) or `hosts`
    (lowercase, no port, at most 253 bytes) not each 1 to 16; at most 16 secrets (`429 QUOTA_EXCEEDED`);
    `limits` sets its monthly ceiling per grantee (#SecretLimits; none: no ceiling, which an operator
    granting a paid credential should not leave), signed as `limits` beside the rest when given, `400
    REJECTED` when malformed, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OpsSecretSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretView]]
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
    body: OpsSecretSetBody,
) -> Optional[Union[Error, OperatorSecretView]]:
    """Set an operator's secret

     A value for every instance it grants whose release declares the name, runs a package in `packages`
    signed by one of `signers`, and binds it to one of `hosts`; an instance's own value and its
    deployment's come first. Setting it again keeps its grants. Signed over `cluster /
    __set_operator_secret / { name, fingerprint, digest, packages, signers, hosts, version }`, never the
    value; `version` is the operator's secrets' change count plus one, which the `428` names
    (`args.version`); the signed request sends it back as `version` beside `operatorProof` (`400`
    without it), and one another change outdated is refused `409 OPERATOR_SECRET_VERSION` before its
    signature is judged. `400 BAD_SECRET` for a name outside A-Z, 0-9 and `_` or a value outside 1 to
    4,096 bytes; `400 REJECTED` for `packages`, `signers` (`did:key` of an Ed25519 key) or `hosts`
    (lowercase, no port, at most 253 bytes) not each 1 to 16; at most 16 secrets (`429 QUOTA_EXCEEDED`);
    `limits` sets its monthly ceiling per grantee (#SecretLimits; none: no ceiling, which an operator
    granting a paid credential should not leave), signed as `limits` beside the rest when given, `400
    REJECTED` when malformed, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        body (OpsSecretSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretView]
    """

    return (
        await asyncio_detailed(
            name=name,
            client=client,
            body=body,
        )
    ).parsed
