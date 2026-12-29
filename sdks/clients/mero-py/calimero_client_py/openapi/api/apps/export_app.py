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
    *,
    body: AppExport,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/export".format(
            app=app,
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
    *,
    client: AuthenticatedClient,
    body: AppExport,
) -> Response[Union[Error, File]]:
    """Export the whole app

     The app's owner or an admin of its organization, with a passkey over this export (`412` first; the
    retry's body adds `confirm`), and never an API key (`403`, whatever its scope). Anyone else is
    refused as `GET /apps/{app}/egress/bytes/log` refuses them. 30 a minute per account, one at a time
    per app (`503 BUSY`), and at most `maxExportStreamsPerNode` exports at once on a node, 32 unless an
    operator sets it (`429 RATE_LIMITED`, with `Retry-After`). An app of more than 200,000 files, 8 GiB
    of state or whose state takes over ten minutes to read is `413 TOO_LARGE`. The step-up is checked
    last, so a refusal above (`429`, or `503` from a node that does not host the app or whose copy is
    behind) leaves the passkey approval unused. No app code runs, and the egress switch does not apply.
    Answers `Content-Type: application/vnd.calimero.stream` as a streamed view does (its record, the
    bytes, the SHA-256 trailer), and the record also carries `manifest`: `{ app, index, atMs, state,
    refs, missing, complete }`, the log index the export is taken at, the app's state as a file of rows
    (`state`: id, size, SHA-256, segments), each file the app holds that may leave and whose segments
    could be had (`refs`: id, size, SHA-256, `contentType`, segments), the files whose segments could
    not be had (`missing`), and `complete`: `missing` is empty. The bytes are the state, then each ref
    in the manifest's order; a segment that cannot be had after the manifest was sent ends the body with
    an error, so a cut stream never looks whole. Never in the export: secrets, a run's logs and the
    files a run holds. A node that does not host the app answers `503`; one that cannot show within 2 s
    that it holds every write confirmed before the request answers `503 NOT_CAUGHT_UP`, and another
    replica may answer; `503` too from one that cannot show the caller still manages the app, and a
    stream already going stops when they no longer do. With `jointAccount`, a member exports for that
    joint account: the approval states who receives it (`to`, a member; the caller when left out), each
    member sends the same request naming the same `to` (`409 JOINT_APPROVALS_NEEDED` until enough did,
    and `needed: 0` for a member it is not for), and it streams once, to `to` alone: a stream cut short
    needs new approvals.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount` and the member who receives it (`to`, the caller when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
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
    body: AppExport,
) -> Optional[Union[Error, File]]:
    """Export the whole app

     The app's owner or an admin of its organization, with a passkey over this export (`412` first; the
    retry's body adds `confirm`), and never an API key (`403`, whatever its scope). Anyone else is
    refused as `GET /apps/{app}/egress/bytes/log` refuses them. 30 a minute per account, one at a time
    per app (`503 BUSY`), and at most `maxExportStreamsPerNode` exports at once on a node, 32 unless an
    operator sets it (`429 RATE_LIMITED`, with `Retry-After`). An app of more than 200,000 files, 8 GiB
    of state or whose state takes over ten minutes to read is `413 TOO_LARGE`. The step-up is checked
    last, so a refusal above (`429`, or `503` from a node that does not host the app or whose copy is
    behind) leaves the passkey approval unused. No app code runs, and the egress switch does not apply.
    Answers `Content-Type: application/vnd.calimero.stream` as a streamed view does (its record, the
    bytes, the SHA-256 trailer), and the record also carries `manifest`: `{ app, index, atMs, state,
    refs, missing, complete }`, the log index the export is taken at, the app's state as a file of rows
    (`state`: id, size, SHA-256, segments), each file the app holds that may leave and whose segments
    could be had (`refs`: id, size, SHA-256, `contentType`, segments), the files whose segments could
    not be had (`missing`), and `complete`: `missing` is empty. The bytes are the state, then each ref
    in the manifest's order; a segment that cannot be had after the manifest was sent ends the body with
    an error, so a cut stream never looks whole. Never in the export: secrets, a run's logs and the
    files a run holds. A node that does not host the app answers `503`; one that cannot show within 2 s
    that it holds every write confirmed before the request answers `503 NOT_CAUGHT_UP`, and another
    replica may answer; `503` too from one that cannot show the caller still manages the app, and a
    stream already going stops when they no longer do. With `jointAccount`, a member exports for that
    joint account: the approval states who receives it (`to`, a member; the caller when left out), each
    member sends the same request naming the same `to` (`409 JOINT_APPROVALS_NEEDED` until enough did,
    and `needed: 0` for a member it is not for), and it streams once, to `to` alone: a stream cut short
    needs new approvals.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount` and the member who receives it (`to`, the caller when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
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
    body: AppExport,
) -> Response[Union[Error, File]]:
    """Export the whole app

     The app's owner or an admin of its organization, with a passkey over this export (`412` first; the
    retry's body adds `confirm`), and never an API key (`403`, whatever its scope). Anyone else is
    refused as `GET /apps/{app}/egress/bytes/log` refuses them. 30 a minute per account, one at a time
    per app (`503 BUSY`), and at most `maxExportStreamsPerNode` exports at once on a node, 32 unless an
    operator sets it (`429 RATE_LIMITED`, with `Retry-After`). An app of more than 200,000 files, 8 GiB
    of state or whose state takes over ten minutes to read is `413 TOO_LARGE`. The step-up is checked
    last, so a refusal above (`429`, or `503` from a node that does not host the app or whose copy is
    behind) leaves the passkey approval unused. No app code runs, and the egress switch does not apply.
    Answers `Content-Type: application/vnd.calimero.stream` as a streamed view does (its record, the
    bytes, the SHA-256 trailer), and the record also carries `manifest`: `{ app, index, atMs, state,
    refs, missing, complete }`, the log index the export is taken at, the app's state as a file of rows
    (`state`: id, size, SHA-256, segments), each file the app holds that may leave and whose segments
    could be had (`refs`: id, size, SHA-256, `contentType`, segments), the files whose segments could
    not be had (`missing`), and `complete`: `missing` is empty. The bytes are the state, then each ref
    in the manifest's order; a segment that cannot be had after the manifest was sent ends the body with
    an error, so a cut stream never looks whole. Never in the export: secrets, a run's logs and the
    files a run holds. A node that does not host the app answers `503`; one that cannot show within 2 s
    that it holds every write confirmed before the request answers `503 NOT_CAUGHT_UP`, and another
    replica may answer; `503` too from one that cannot show the caller still manages the app, and a
    stream already going stops when they no longer do. With `jointAccount`, a member exports for that
    joint account: the approval states who receives it (`to`, a member; the caller when left out), each
    member sends the same request naming the same `to` (`409 JOINT_APPROVALS_NEEDED` until enough did,
    and `needed: 0` for a member it is not for), and it streams once, to `to` alone: a stream cut short
    needs new approvals.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount` and the member who receives it (`to`, the caller when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, File]]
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
    body: AppExport,
) -> Optional[Union[Error, File]]:
    """Export the whole app

     The app's owner or an admin of its organization, with a passkey over this export (`412` first; the
    retry's body adds `confirm`), and never an API key (`403`, whatever its scope). Anyone else is
    refused as `GET /apps/{app}/egress/bytes/log` refuses them. 30 a minute per account, one at a time
    per app (`503 BUSY`), and at most `maxExportStreamsPerNode` exports at once on a node, 32 unless an
    operator sets it (`429 RATE_LIMITED`, with `Retry-After`). An app of more than 200,000 files, 8 GiB
    of state or whose state takes over ten minutes to read is `413 TOO_LARGE`. The step-up is checked
    last, so a refusal above (`429`, or `503` from a node that does not host the app or whose copy is
    behind) leaves the passkey approval unused. No app code runs, and the egress switch does not apply.
    Answers `Content-Type: application/vnd.calimero.stream` as a streamed view does (its record, the
    bytes, the SHA-256 trailer), and the record also carries `manifest`: `{ app, index, atMs, state,
    refs, missing, complete }`, the log index the export is taken at, the app's state as a file of rows
    (`state`: id, size, SHA-256, segments), each file the app holds that may leave and whose segments
    could be had (`refs`: id, size, SHA-256, `contentType`, segments), the files whose segments could
    not be had (`missing`), and `complete`: `missing` is empty. The bytes are the state, then each ref
    in the manifest's order; a segment that cannot be had after the manifest was sent ends the body with
    an error, so a cut stream never looks whole. Never in the export: secrets, a run's logs and the
    files a run holds. A node that does not host the app answers `503`; one that cannot show within 2 s
    that it holds every write confirmed before the request answers `503 NOT_CAUGHT_UP`, and another
    replica may answer; `503` too from one that cannot show the caller still manages the app, and a
    stream already going stops when they no longer do. With `jointAccount`, a member exports for that
    joint account: the approval states who receives it (`to`, a member; the caller when left out), each
    member sends the same request naming the same `to` (`409 JOINT_APPROVALS_NEEDED` until enough did,
    and `needed: 0` for a member it is not for), and it streams once, to `to` alone: a stream cut short
    needs new approvals.

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppExport): What an export carries: `confirm` after a `412`; for a joint account's,
            `jointAccount` and the member who receives it (`to`, the caller when left out).

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, File]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
