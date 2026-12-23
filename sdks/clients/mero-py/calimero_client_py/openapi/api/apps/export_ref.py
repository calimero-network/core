from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_export import AppExport
from ...models.error import Error
from ...types import File, FileTypes
from io import BytesIO
from typing import cast


def _get_kwargs(
    app: str,
    reference: str,
    *,
    body: AppExport,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/export/{reference}".format(
            app=app,
            reference=reference,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, File]]:
    if response.status_code == 200:
        response_200 = File(payload=BytesIO(response.content))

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

    if response.status_code == 412:
        response_412 = Error.from_dict(response.json())

        return response_412

    if response.status_code == 413:
        response_413 = Error.from_dict(response.json())

        return response_413

    if response.status_code == 415:
        response_415 = Error.from_dict(response.json())

        return response_415

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, File]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    reference: str,
    *,
    client: AuthenticatedClient,
    body: AppExport,
) -> Response[Union[Error, File]]:
    """Export one file of the app

     The owner and the organization's members, 30 a minute per account (shared with the whole-app
    export), held to the files routes' reach rules: a key scoped to methods without `__blob` is `403`.
    One file the app holds, as a streamed view sends it: no app code, no egress switch. A file the app
    does not hold, one held by another app and one that may not leave are `404`. The stream stops when
    the caller stops being a member. A node streams at most `maxRefExportStreamsPerNode` single-file
    exports at once, 24 unless an operator sets it (`429 RATE_LIMITED`, with `Retry-After`). Where a
    joint account owns the organization, a member alone is `403`: its members export the file with
    `jointAccount`, as the whole app (`412`, or `409 JOINT_SIGNATURE_REQUIRED` with a signing key, then
    `409 JOINT_APPROVALS_NEEDED` until enough approved), to `to` alone, once.

    **Who:** signed in (a session or an API key). **Step-up:** answers `412 CONFIRM_REQUIRED` first;
    send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        reference (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount`, the member who receives it (`to`, the caller when left out) and
            `jointSignature` after a `409 JOINT_SIGNATURE_REQUIRED`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
        reference=reference,
        body=body,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    reference: str,
    *,
    client: AuthenticatedClient,
    body: AppExport,
) -> Optional[Union[Error, File]]:
    """Export one file of the app

     The owner and the organization's members, 30 a minute per account (shared with the whole-app
    export), held to the files routes' reach rules: a key scoped to methods without `__blob` is `403`.
    One file the app holds, as a streamed view sends it: no app code, no egress switch. A file the app
    does not hold, one held by another app and one that may not leave are `404`. The stream stops when
    the caller stops being a member. A node streams at most `maxRefExportStreamsPerNode` single-file
    exports at once, 24 unless an operator sets it (`429 RATE_LIMITED`, with `Retry-After`). Where a
    joint account owns the organization, a member alone is `403`: its members export the file with
    `jointAccount`, as the whole app (`412`, or `409 JOINT_SIGNATURE_REQUIRED` with a signing key, then
    `409 JOINT_APPROVALS_NEEDED` until enough approved), to `to` alone, once.

    **Who:** signed in (a session or an API key). **Step-up:** answers `412 CONFIRM_REQUIRED` first;
    send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        reference (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount`, the member who receives it (`to`, the caller when left out) and
            `jointSignature` after a `409 JOINT_SIGNATURE_REQUIRED`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return sync_detailed(
        app=app,
        reference=reference,
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    app: str,
    reference: str,
    *,
    client: AuthenticatedClient,
    body: AppExport,
) -> Response[Union[Error, File]]:
    """Export one file of the app

     The owner and the organization's members, 30 a minute per account (shared with the whole-app
    export), held to the files routes' reach rules: a key scoped to methods without `__blob` is `403`.
    One file the app holds, as a streamed view sends it: no app code, no egress switch. A file the app
    does not hold, one held by another app and one that may not leave are `404`. The stream stops when
    the caller stops being a member. A node streams at most `maxRefExportStreamsPerNode` single-file
    exports at once, 24 unless an operator sets it (`429 RATE_LIMITED`, with `Retry-After`). Where a
    joint account owns the organization, a member alone is `403`: its members export the file with
    `jointAccount`, as the whole app (`412`, or `409 JOINT_SIGNATURE_REQUIRED` with a signing key, then
    `409 JOINT_APPROVALS_NEEDED` until enough approved), to `to` alone, once.

    **Who:** signed in (a session or an API key). **Step-up:** answers `412 CONFIRM_REQUIRED` first;
    send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        reference (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount`, the member who receives it (`to`, the caller when left out) and
            `jointSignature` after a `409 JOINT_SIGNATURE_REQUIRED`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
    """

    kwargs = _get_kwargs(
        app=app,
        reference=reference,
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    reference: str,
    *,
    client: AuthenticatedClient,
    body: AppExport,
) -> Optional[Union[Error, File]]:
    """Export one file of the app

     The owner and the organization's members, 30 a minute per account (shared with the whole-app
    export), held to the files routes' reach rules: a key scoped to methods without `__blob` is `403`.
    One file the app holds, as a streamed view sends it: no app code, no egress switch. A file the app
    does not hold, one held by another app and one that may not leave are `404`. The stream stops when
    the caller stops being a member. A node streams at most `maxRefExportStreamsPerNode` single-file
    exports at once, 24 unless an operator sets it (`429 RATE_LIMITED`, with `Retry-After`). Where a
    joint account owns the organization, a member alone is `403`: its members export the file with
    `jointAccount`, as the whole app (`412`, or `409 JOINT_SIGNATURE_REQUIRED` with a signing key, then
    `409 JOINT_APPROVALS_NEEDED` until enough approved), to `to` alone, once.

    **Who:** signed in (a session or an API key). **Step-up:** answers `412 CONFIRM_REQUIRED` first;
    send the same request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        reference (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount`, the member who receives it (`to`, the caller when left out) and
            `jointSignature` after a `409 JOINT_SIGNATURE_REQUIRED`.

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return (
        await asyncio_detailed(
            app=app,
            reference=reference,
            client=client,
            body=body,
        )
    ).parsed
