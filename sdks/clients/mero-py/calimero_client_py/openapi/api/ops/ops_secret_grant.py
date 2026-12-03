from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.operator_grant_change import OperatorGrantChange
from ...models.operator_secret_view import OperatorSecretView
from typing import cast


def _get_kwargs(
    name: str,
    grantee: str,
    *,
    body: OperatorGrantChange,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/ops/secrets/{name}/grants/{grantee}".format(
            name=name,
            grantee=grantee,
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

    if response.status_code == 404:
        response_404 = Error.from_dict(response.json())

        return response_404

    if response.status_code == 409:
        response_409 = Error.from_dict(response.json())

        return response_409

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
    grantee: str,
    *,
    client: AuthenticatedClient,
    body: OperatorGrantChange,
) -> Response[Union[Error, OperatorSecretView]]:
    """Grant an operator's secret

     To one instance (`app:<id>`), every instance of an organization (`org:<id>`) or every instance an
    account made and still owns (`account:<id>`), which need not exist yet, under the body's billing
    `label`; an organization's grant reaches an instance only while it is in that organization, an
    account's only while the account that made the instance owns it (a hand-over or an organization's
    recovery ends it), and an instance deleted, moved or handed on loses its own grant (on a sharded
    cluster once root's mirror of its organization takes the change), as does an organization deleted.
    Granting one it holds under the same label changes nothing; another label replaces it. Signed over
    `cluster / __grant_operator_secret / { name, grantee, label, version }` (`label` `null` for none),
    the body carrying `version` beside `operatorProof` as for a set; `400 REJECTED` for a grantee not
    shaped as the cluster mints ids, a malformed label or an account's grant without one, `404` when the
    operator holds none of that name, at most 4,096 grants per secret (`429 QUOTA_EXCEEDED`).

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        grantee (str):
        body (OperatorGrantChange): A grant of an operator's secret: the operator's billing
            `label` of it (1 to 64 of a-z, 0-9, `_` and `-`; needed for an `account:` grant), then, as
            an `OperatorSecretChange`, the operator's proof and the `version` the `428` named.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretView]]
    """

    kwargs = _get_kwargs(
        name=name,
        grantee=grantee,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    name: str,
    grantee: str,
    *,
    client: AuthenticatedClient,
    body: OperatorGrantChange,
) -> Optional[Union[Error, OperatorSecretView]]:
    """Grant an operator's secret

     To one instance (`app:<id>`), every instance of an organization (`org:<id>`) or every instance an
    account made and still owns (`account:<id>`), which need not exist yet, under the body's billing
    `label`; an organization's grant reaches an instance only while it is in that organization, an
    account's only while the account that made the instance owns it (a hand-over or an organization's
    recovery ends it), and an instance deleted, moved or handed on loses its own grant (on a sharded
    cluster once root's mirror of its organization takes the change), as does an organization deleted.
    Granting one it holds under the same label changes nothing; another label replaces it. Signed over
    `cluster / __grant_operator_secret / { name, grantee, label, version }` (`label` `null` for none),
    the body carrying `version` beside `operatorProof` as for a set; `400 REJECTED` for a grantee not
    shaped as the cluster mints ids, a malformed label or an account's grant without one, `404` when the
    operator holds none of that name, at most 4,096 grants per secret (`429 QUOTA_EXCEEDED`).

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        grantee (str):
        body (OperatorGrantChange): A grant of an operator's secret: the operator's billing
            `label` of it (1 to 64 of a-z, 0-9, `_` and `-`; needed for an `account:` grant), then, as
            an `OperatorSecretChange`, the operator's proof and the `version` the `428` named.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretView]
    """

    return sync_detailed(
        name=name,
        grantee=grantee,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    name: str,
    grantee: str,
    *,
    client: AuthenticatedClient,
    body: OperatorGrantChange,
) -> Response[Union[Error, OperatorSecretView]]:
    """Grant an operator's secret

     To one instance (`app:<id>`), every instance of an organization (`org:<id>`) or every instance an
    account made and still owns (`account:<id>`), which need not exist yet, under the body's billing
    `label`; an organization's grant reaches an instance only while it is in that organization, an
    account's only while the account that made the instance owns it (a hand-over or an organization's
    recovery ends it), and an instance deleted, moved or handed on loses its own grant (on a sharded
    cluster once root's mirror of its organization takes the change), as does an organization deleted.
    Granting one it holds under the same label changes nothing; another label replaces it. Signed over
    `cluster / __grant_operator_secret / { name, grantee, label, version }` (`label` `null` for none),
    the body carrying `version` beside `operatorProof` as for a set; `400 REJECTED` for a grantee not
    shaped as the cluster mints ids, a malformed label or an account's grant without one, `404` when the
    operator holds none of that name, at most 4,096 grants per secret (`429 QUOTA_EXCEEDED`).

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        grantee (str):
        body (OperatorGrantChange): A grant of an operator's secret: the operator's billing
            `label` of it (1 to 64 of a-z, 0-9, `_` and `-`; needed for an `account:` grant), then, as
            an `OperatorSecretChange`, the operator's proof and the `version` the `428` named.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, OperatorSecretView]]
    """

    kwargs = _get_kwargs(
        name=name,
        grantee=grantee,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    name: str,
    grantee: str,
    *,
    client: AuthenticatedClient,
    body: OperatorGrantChange,
) -> Optional[Union[Error, OperatorSecretView]]:
    """Grant an operator's secret

     To one instance (`app:<id>`), every instance of an organization (`org:<id>`) or every instance an
    account made and still owns (`account:<id>`), which need not exist yet, under the body's billing
    `label`; an organization's grant reaches an instance only while it is in that organization, an
    account's only while the account that made the instance owns it (a hand-over or an organization's
    recovery ends it), and an instance deleted, moved or handed on loses its own grant (on a sharded
    cluster once root's mirror of its organization takes the change), as does an organization deleted.
    Granting one it holds under the same label changes nothing; another label replaces it. Signed over
    `cluster / __grant_operator_secret / { name, grantee, label, version }` (`label` `null` for none),
    the body carrying `version` beside `operatorProof` as for a set; `400 REJECTED` for a grantee not
    shaped as the cluster mints ids, a malformed label or an account's grant without one, `404` when the
    operator holds none of that name, at most 4,096 grants per secret (`429 QUOTA_EXCEEDED`).

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        name (str):
        grantee (str):
        body (OperatorGrantChange): A grant of an operator's secret: the operator's billing
            `label` of it (1 to 64 of a-z, 0-9, `_` and `-`; needed for an `account:` grant), then, as
            an `OperatorSecretChange`, the operator's proof and the `version` the `428` named.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, OperatorSecretView]
    """

    return (
        await asyncio_detailed(
            name=name,
            grantee=grantee,
            client=client,
            body=body,
        )
    ).parsed
