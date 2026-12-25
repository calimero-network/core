from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_names import AppNames
from ...models.error import Error
from ...models.ops_app_names_set_body import OpsAppNamesSetBody
from typing import cast


def _get_kwargs(
    *,
    body: OpsAppNamesSetBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/ops/app-names",
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppNames, Error]]:
    if response.status_code == 200:
        response_200 = AppNames.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[AppNames, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: OpsAppNamesSetBody,
) -> Response[Union[AppNames, Error]]:
    """Set the names packages are served at

     Every name at once: `{name}.{apps domain}` serves its package's frontend, and a name left out is
    gone. A name is lowercase letters, digits and inner hyphens, at most 63 characters and not 52; the
    package need not be installed yet (its name answers `404` until it is). Signed over `cluster /
    __app_names / { names }`; `400 REJECTED` for a name that is none of these or past 64 names; `400
    NOT_SERVING` on a cluster that serves no frontends; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsAppNamesSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppNames, Error]]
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
    client: AuthenticatedClient,
    body: OpsAppNamesSetBody,
) -> Optional[Union[AppNames, Error]]:
    """Set the names packages are served at

     Every name at once: `{name}.{apps domain}` serves its package's frontend, and a name left out is
    gone. A name is lowercase letters, digits and inner hyphens, at most 63 characters and not 52; the
    package need not be installed yet (its name answers `404` until it is). Signed over `cluster /
    __app_names / { names }`; `400 REJECTED` for a name that is none of these or past 64 names; `400
    NOT_SERVING` on a cluster that serves no frontends; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsAppNamesSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppNames, Error]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: OpsAppNamesSetBody,
) -> Response[Union[AppNames, Error]]:
    """Set the names packages are served at

     Every name at once: `{name}.{apps domain}` serves its package's frontend, and a name left out is
    gone. A name is lowercase letters, digits and inner hyphens, at most 63 characters and not 52; the
    package need not be installed yet (its name answers `404` until it is). Signed over `cluster /
    __app_names / { names }`; `400 REJECTED` for a name that is none of these or past 64 names; `400
    NOT_SERVING` on a cluster that serves no frontends; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsAppNamesSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppNames, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: OpsAppNamesSetBody,
) -> Optional[Union[AppNames, Error]]:
    """Set the names packages are served at

     Every name at once: `{name}.{apps domain}` serves its package's frontend, and a name left out is
    gone. A name is lowercase letters, digits and inner hyphens, at most 63 characters and not 52; the
    package need not be installed yet (its name answers `404` until it is). Signed over `cluster /
    __app_names / { names }`; `400 REJECTED` for a name that is none of these or past 64 names; `400
    NOT_SERVING` on a cluster that serves no frontends; `409 FEATURE_NOT_ACTIVE` below cluster version
    1.0.3.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        body (OpsAppNamesSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppNames, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
