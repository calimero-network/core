from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_restored import AppRestored
from ...models.error import Error
from ...models.ops_restore_body import OpsRestoreBody
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: OpsRestoreBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/ops/apps/{app}/restore".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[AppRestored, Error]]:
    if response.status_code == 200:
        response_200 = AppRestored.from_dict(response.json())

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
) -> Response[Union[AppRestored, Error]]:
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
    body: OpsRestoreBody,
) -> Response[Union[AppRestored, Error]]:
    """Restore an app from its sealed backup

     Signed over `<app> / __restore_app / { org, backup, sha256, index, unproven, group, replicas,
    bundle, computeBundle, useBackupSecrets }`: the organization the app is in, the backup, the group
    the app leaves, the nodes and the code it runs on after. Below the cluster version of
    `operatorStatements`, over `{ backup, sha256 }`, for a pinned instance (its record's `lineage`)
    `bundle` and `computeBundle` too, and with `useBackupSecrets` also `useBackupSecrets: true`. The app
    keeps the secret values it had when the restore started; where its group does not confirm them, `409
    PRESENT_SECRETS_UNREACHABLE` and nothing is restored, unless `useBackupSecrets` takes the backup's
    (only from the cluster version of `presentSecrets` on: `409 FEATURE_NOT_ACTIVE` below it). An app
    that waits for its backup in a cluster founded again gets the backup's without it. `built` names a
    state built on the receiving node (`POST /ops/apps/{app}/build`) instead of a backup, which is kept
    for `restoreFilesKeptHours`; one that nothing proves (`-unproven` in its name, and so in what is
    signed) is refused `409 NOT_PROVEN` unless `unproven` is sent. `group` names the app group the
    caller expects to replace: `409 APP_GROUP_CHANGED`, and nothing is changed, where the app is in
    another one by then. An app of an organization a joint account owns is restored only while it waits
    for its backup in a cluster founded again, until that restore is done (from the cluster version of
    `jointRestores` on: `409 FEATURE_NOT_ACTIVE` below it), and never from a state that nothing proves;
    any other is refused `400 REJECTED` before the signature is asked for. The bytes of the app's files
    come from beside the backup, `{app}/segments` of `--backup-dir` or a node that serves them; `409
    RECOVERY_SEGMENTS_MISSING` names what is nowhere. The receiving node holds the backup (`backup`, in
    `{app}/` of its `--backup-dir` or, on the founder of a cluster founded again, of `--restore-from`,
    first there for an app that waits for its backup; when left out, the one an earlier restore that is
    not done took, else the newest of the app's present group, or after a founding of the group backed
    up last) and seeds the restore; answers once every replica holds the restored state: the rows
    restored, the backup (`format` 0, with `merod` and `release` `null`, for one written before
    manifests) and the app group's Raft status. `recovery` restores from a recovery-disk file instead
    (in the app's holder's directory under `--recover-from`, else `--recovery-dir`), opened with the
    data key its holder opened from it (hex); `backup` is then the file's name and `sha256` its body's.
    A pinned instance (its record's `lineage`) is restored only from a backup whose bundle a release of
    its own package and publisher ships (`409 OUTSIDE_LINEAGE`), never one older than its `floor` (`409
    LINEAGE_OLDER_RELEASE`), whoever signs it, each before the signature is asked for.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsRestoreBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppRestored, Error]]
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
    body: OpsRestoreBody,
) -> Optional[Union[AppRestored, Error]]:
    """Restore an app from its sealed backup

     Signed over `<app> / __restore_app / { org, backup, sha256, index, unproven, group, replicas,
    bundle, computeBundle, useBackupSecrets }`: the organization the app is in, the backup, the group
    the app leaves, the nodes and the code it runs on after. Below the cluster version of
    `operatorStatements`, over `{ backup, sha256 }`, for a pinned instance (its record's `lineage`)
    `bundle` and `computeBundle` too, and with `useBackupSecrets` also `useBackupSecrets: true`. The app
    keeps the secret values it had when the restore started; where its group does not confirm them, `409
    PRESENT_SECRETS_UNREACHABLE` and nothing is restored, unless `useBackupSecrets` takes the backup's
    (only from the cluster version of `presentSecrets` on: `409 FEATURE_NOT_ACTIVE` below it). An app
    that waits for its backup in a cluster founded again gets the backup's without it. `built` names a
    state built on the receiving node (`POST /ops/apps/{app}/build`) instead of a backup, which is kept
    for `restoreFilesKeptHours`; one that nothing proves (`-unproven` in its name, and so in what is
    signed) is refused `409 NOT_PROVEN` unless `unproven` is sent. `group` names the app group the
    caller expects to replace: `409 APP_GROUP_CHANGED`, and nothing is changed, where the app is in
    another one by then. An app of an organization a joint account owns is restored only while it waits
    for its backup in a cluster founded again, until that restore is done (from the cluster version of
    `jointRestores` on: `409 FEATURE_NOT_ACTIVE` below it), and never from a state that nothing proves;
    any other is refused `400 REJECTED` before the signature is asked for. The bytes of the app's files
    come from beside the backup, `{app}/segments` of `--backup-dir` or a node that serves them; `409
    RECOVERY_SEGMENTS_MISSING` names what is nowhere. The receiving node holds the backup (`backup`, in
    `{app}/` of its `--backup-dir` or, on the founder of a cluster founded again, of `--restore-from`,
    first there for an app that waits for its backup; when left out, the one an earlier restore that is
    not done took, else the newest of the app's present group, or after a founding of the group backed
    up last) and seeds the restore; answers once every replica holds the restored state: the rows
    restored, the backup (`format` 0, with `merod` and `release` `null`, for one written before
    manifests) and the app group's Raft status. `recovery` restores from a recovery-disk file instead
    (in the app's holder's directory under `--recover-from`, else `--recovery-dir`), opened with the
    data key its holder opened from it (hex); `backup` is then the file's name and `sha256` its body's.
    A pinned instance (its record's `lineage`) is restored only from a backup whose bundle a release of
    its own package and publisher ships (`409 OUTSIDE_LINEAGE`), never one older than its `floor` (`409
    LINEAGE_OLDER_RELEASE`), whoever signs it, each before the signature is asked for.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsRestoreBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppRestored, Error]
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
    body: OpsRestoreBody,
) -> Response[Union[AppRestored, Error]]:
    """Restore an app from its sealed backup

     Signed over `<app> / __restore_app / { org, backup, sha256, index, unproven, group, replicas,
    bundle, computeBundle, useBackupSecrets }`: the organization the app is in, the backup, the group
    the app leaves, the nodes and the code it runs on after. Below the cluster version of
    `operatorStatements`, over `{ backup, sha256 }`, for a pinned instance (its record's `lineage`)
    `bundle` and `computeBundle` too, and with `useBackupSecrets` also `useBackupSecrets: true`. The app
    keeps the secret values it had when the restore started; where its group does not confirm them, `409
    PRESENT_SECRETS_UNREACHABLE` and nothing is restored, unless `useBackupSecrets` takes the backup's
    (only from the cluster version of `presentSecrets` on: `409 FEATURE_NOT_ACTIVE` below it). An app
    that waits for its backup in a cluster founded again gets the backup's without it. `built` names a
    state built on the receiving node (`POST /ops/apps/{app}/build`) instead of a backup, which is kept
    for `restoreFilesKeptHours`; one that nothing proves (`-unproven` in its name, and so in what is
    signed) is refused `409 NOT_PROVEN` unless `unproven` is sent. `group` names the app group the
    caller expects to replace: `409 APP_GROUP_CHANGED`, and nothing is changed, where the app is in
    another one by then. An app of an organization a joint account owns is restored only while it waits
    for its backup in a cluster founded again, until that restore is done (from the cluster version of
    `jointRestores` on: `409 FEATURE_NOT_ACTIVE` below it), and never from a state that nothing proves;
    any other is refused `400 REJECTED` before the signature is asked for. The bytes of the app's files
    come from beside the backup, `{app}/segments` of `--backup-dir` or a node that serves them; `409
    RECOVERY_SEGMENTS_MISSING` names what is nowhere. The receiving node holds the backup (`backup`, in
    `{app}/` of its `--backup-dir` or, on the founder of a cluster founded again, of `--restore-from`,
    first there for an app that waits for its backup; when left out, the one an earlier restore that is
    not done took, else the newest of the app's present group, or after a founding of the group backed
    up last) and seeds the restore; answers once every replica holds the restored state: the rows
    restored, the backup (`format` 0, with `merod` and `release` `null`, for one written before
    manifests) and the app group's Raft status. `recovery` restores from a recovery-disk file instead
    (in the app's holder's directory under `--recover-from`, else `--recovery-dir`), opened with the
    data key its holder opened from it (hex); `backup` is then the file's name and `sha256` its body's.
    A pinned instance (its record's `lineage`) is restored only from a backup whose bundle a release of
    its own package and publisher ships (`409 OUTSIDE_LINEAGE`), never one older than its `floor` (`409
    LINEAGE_OLDER_RELEASE`), whoever signs it, each before the signature is asked for.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsRestoreBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[AppRestored, Error]]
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
    body: OpsRestoreBody,
) -> Optional[Union[AppRestored, Error]]:
    """Restore an app from its sealed backup

     Signed over `<app> / __restore_app / { org, backup, sha256, index, unproven, group, replicas,
    bundle, computeBundle, useBackupSecrets }`: the organization the app is in, the backup, the group
    the app leaves, the nodes and the code it runs on after. Below the cluster version of
    `operatorStatements`, over `{ backup, sha256 }`, for a pinned instance (its record's `lineage`)
    `bundle` and `computeBundle` too, and with `useBackupSecrets` also `useBackupSecrets: true`. The app
    keeps the secret values it had when the restore started; where its group does not confirm them, `409
    PRESENT_SECRETS_UNREACHABLE` and nothing is restored, unless `useBackupSecrets` takes the backup's
    (only from the cluster version of `presentSecrets` on: `409 FEATURE_NOT_ACTIVE` below it). An app
    that waits for its backup in a cluster founded again gets the backup's without it. `built` names a
    state built on the receiving node (`POST /ops/apps/{app}/build`) instead of a backup, which is kept
    for `restoreFilesKeptHours`; one that nothing proves (`-unproven` in its name, and so in what is
    signed) is refused `409 NOT_PROVEN` unless `unproven` is sent. `group` names the app group the
    caller expects to replace: `409 APP_GROUP_CHANGED`, and nothing is changed, where the app is in
    another one by then. An app of an organization a joint account owns is restored only while it waits
    for its backup in a cluster founded again, until that restore is done (from the cluster version of
    `jointRestores` on: `409 FEATURE_NOT_ACTIVE` below it), and never from a state that nothing proves;
    any other is refused `400 REJECTED` before the signature is asked for. The bytes of the app's files
    come from beside the backup, `{app}/segments` of `--backup-dir` or a node that serves them; `409
    RECOVERY_SEGMENTS_MISSING` names what is nowhere. The receiving node holds the backup (`backup`, in
    `{app}/` of its `--backup-dir` or, on the founder of a cluster founded again, of `--restore-from`,
    first there for an app that waits for its backup; when left out, the one an earlier restore that is
    not done took, else the newest of the app's present group, or after a founding of the group backed
    up last) and seeds the restore; answers once every replica holds the restored state: the rows
    restored, the backup (`format` 0, with `merod` and `release` `null`, for one written before
    manifests) and the app group's Raft status. `recovery` restores from a recovery-disk file instead
    (in the app's holder's directory under `--recover-from`, else `--recovery-dir`), opened with the
    data key its holder opened from it (hex); `backup` is then the file's name and `sha256` its body's.
    A pinned instance (its record's `lineage`) is restored only from a backup whose bundle a release of
    its own package and publisher ships (`409 OUTSIDE_LINEAGE`), never one older than its `floor` (`409
    LINEAGE_OLDER_RELEASE`), whoever signs it, each before the signature is asked for.

    **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first;
    send it again with `operatorProof`, the operator key's signature over `details.message` and its
    `nonce`.

    Args:
        app (str):
        body (OpsRestoreBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[AppRestored, Error]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
