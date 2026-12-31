from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_upgrade_body import AppUpgradeBody
from ...models.error import Error
from ...models.upgrade_applied import UpgradeApplied
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: AppUpgradeBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/upgrade".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, UpgradeApplied]]:
    if response.status_code == 200:
        response_200 = UpgradeApplied.from_dict(response.json())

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

    if response.status_code == 422:
        response_422 = Error.from_dict(response.json())

        return response_422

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
) -> Response[Union[Error, UpgradeApplied]]:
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
    body: AppUpgradeBody,
) -> Response[Union[Error, UpgradeApplied]]:
    r"""Upgrade an app instance

     To a release (`version`, of the app's own package unless `package` names another) or a `bundle`,
    code only: the state stays and is read by the new code. An owner or admin of the app's organization,
    whatever the package's manifest declares (`403 FORBIDDEN` for anyone else, before the step-up), with
    a step-up over `{ bundle, migrate, manifest }`; an upgrade key signs in place of it, and its account
    is judged the same. Where the release uses (`mode = \"create\"`) apps the instance lacks, the
    statement also names them (`adds`: by name, `{ package, version }`), and each is created and linked
    first, with organization access only, then the app moves. Every one of them, and what each creates
    in turn, is judged before the step-up (the owner's app quota for all of them, `429 QUOTA_EXCEEDED`;
    `400 UNIT_TOO_DEEP`; `409 USES_NOT_INSTALLED`; placement). One whose `init` fails is deleted with
    its link (`422 INIT_FAILED`), the app stays on its release, and a retry creates only those still
    missing; an upgrade key creates none (`403 FORBIDDEN`), and below cluster version 1.0.2 it is `409
    FEATURE_NOT_ACTIVE`, both before the step-up. A refused or failed upgrade leaves the app on its
    release and answers `422 UPGRADE_FAILED` with the app log's error in `details`
    (`MigrationsNotSupported` when `migrate` is named: there are no migrations in this version). `error`
    is the app log's error value (`null` when it ran), free-form: the app's own. An instance created
    from a deployment moves only to the release its deployment offers for its package (naming no version
    accepts that offer): another version, another package or a `bundle` is `409 OUTSIDE_DEPLOYMENT`,
    before the step-up. Where the app's policy asks for a second approver, an update the log cannot
    classify (a part's release no longer installed) is classified `red` (`unclassified`) and needs the
    second approver. An instance of a release declaring `lineage: pinned` (its record's `lineage`) moves
    only to a release of that package, signed by the same publisher: another package or a `bundle` is
    `409 OUTSIDE_LINEAGE`, an older release `409 LINEAGE_OLDER_RELEASE`, before the step-up. With
    `moveLineage: true` an owner or admin of the app's organization (never an operator, an upgrade key,
    an auto-update or a publisher) moves it to a release of another package it may use: the update is
    red (`movesLineage`), the step-up statement names the target package, version and signer, the pin is
    re-targeted to it from then on (versions of unrelated packages are not compared), and below cluster
    version 1.0.2 it is `409 FEATURE_NOT_ACTIVE`. Where the policy asks for a second approver, the first
    approval names the same package and version (`POST /apps/{app}/upgrade-approvals`). A restore point
    is taken first, the week's way back (`POST /apps/{app}/undo`); where none can be, `503
    RESTORE_POINT_NOT_TAKEN` and nothing ran, unless `withoutRestorePoint` says to go on without one.
    With `jointAccount`, a member acts for that joint account: the step-up is the member's approval of
    this exact request, and it goes through once enough members made it (`409 JOINT_APPROVALS_NEEDED`
    until then).

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppUpgradeBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, UpgradeApplied]]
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
    body: AppUpgradeBody,
) -> Optional[Union[Error, UpgradeApplied]]:
    r"""Upgrade an app instance

     To a release (`version`, of the app's own package unless `package` names another) or a `bundle`,
    code only: the state stays and is read by the new code. An owner or admin of the app's organization,
    whatever the package's manifest declares (`403 FORBIDDEN` for anyone else, before the step-up), with
    a step-up over `{ bundle, migrate, manifest }`; an upgrade key signs in place of it, and its account
    is judged the same. Where the release uses (`mode = \"create\"`) apps the instance lacks, the
    statement also names them (`adds`: by name, `{ package, version }`), and each is created and linked
    first, with organization access only, then the app moves. Every one of them, and what each creates
    in turn, is judged before the step-up (the owner's app quota for all of them, `429 QUOTA_EXCEEDED`;
    `400 UNIT_TOO_DEEP`; `409 USES_NOT_INSTALLED`; placement). One whose `init` fails is deleted with
    its link (`422 INIT_FAILED`), the app stays on its release, and a retry creates only those still
    missing; an upgrade key creates none (`403 FORBIDDEN`), and below cluster version 1.0.2 it is `409
    FEATURE_NOT_ACTIVE`, both before the step-up. A refused or failed upgrade leaves the app on its
    release and answers `422 UPGRADE_FAILED` with the app log's error in `details`
    (`MigrationsNotSupported` when `migrate` is named: there are no migrations in this version). `error`
    is the app log's error value (`null` when it ran), free-form: the app's own. An instance created
    from a deployment moves only to the release its deployment offers for its package (naming no version
    accepts that offer): another version, another package or a `bundle` is `409 OUTSIDE_DEPLOYMENT`,
    before the step-up. Where the app's policy asks for a second approver, an update the log cannot
    classify (a part's release no longer installed) is classified `red` (`unclassified`) and needs the
    second approver. An instance of a release declaring `lineage: pinned` (its record's `lineage`) moves
    only to a release of that package, signed by the same publisher: another package or a `bundle` is
    `409 OUTSIDE_LINEAGE`, an older release `409 LINEAGE_OLDER_RELEASE`, before the step-up. With
    `moveLineage: true` an owner or admin of the app's organization (never an operator, an upgrade key,
    an auto-update or a publisher) moves it to a release of another package it may use: the update is
    red (`movesLineage`), the step-up statement names the target package, version and signer, the pin is
    re-targeted to it from then on (versions of unrelated packages are not compared), and below cluster
    version 1.0.2 it is `409 FEATURE_NOT_ACTIVE`. Where the policy asks for a second approver, the first
    approval names the same package and version (`POST /apps/{app}/upgrade-approvals`). A restore point
    is taken first, the week's way back (`POST /apps/{app}/undo`); where none can be, `503
    RESTORE_POINT_NOT_TAKEN` and nothing ran, unless `withoutRestorePoint` says to go on without one.
    With `jointAccount`, a member acts for that joint account: the step-up is the member's approval of
    this exact request, and it goes through once enough members made it (`409 JOINT_APPROVALS_NEEDED`
    until then).

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppUpgradeBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, UpgradeApplied]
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
    body: AppUpgradeBody,
) -> Response[Union[Error, UpgradeApplied]]:
    r"""Upgrade an app instance

     To a release (`version`, of the app's own package unless `package` names another) or a `bundle`,
    code only: the state stays and is read by the new code. An owner or admin of the app's organization,
    whatever the package's manifest declares (`403 FORBIDDEN` for anyone else, before the step-up), with
    a step-up over `{ bundle, migrate, manifest }`; an upgrade key signs in place of it, and its account
    is judged the same. Where the release uses (`mode = \"create\"`) apps the instance lacks, the
    statement also names them (`adds`: by name, `{ package, version }`), and each is created and linked
    first, with organization access only, then the app moves. Every one of them, and what each creates
    in turn, is judged before the step-up (the owner's app quota for all of them, `429 QUOTA_EXCEEDED`;
    `400 UNIT_TOO_DEEP`; `409 USES_NOT_INSTALLED`; placement). One whose `init` fails is deleted with
    its link (`422 INIT_FAILED`), the app stays on its release, and a retry creates only those still
    missing; an upgrade key creates none (`403 FORBIDDEN`), and below cluster version 1.0.2 it is `409
    FEATURE_NOT_ACTIVE`, both before the step-up. A refused or failed upgrade leaves the app on its
    release and answers `422 UPGRADE_FAILED` with the app log's error in `details`
    (`MigrationsNotSupported` when `migrate` is named: there are no migrations in this version). `error`
    is the app log's error value (`null` when it ran), free-form: the app's own. An instance created
    from a deployment moves only to the release its deployment offers for its package (naming no version
    accepts that offer): another version, another package or a `bundle` is `409 OUTSIDE_DEPLOYMENT`,
    before the step-up. Where the app's policy asks for a second approver, an update the log cannot
    classify (a part's release no longer installed) is classified `red` (`unclassified`) and needs the
    second approver. An instance of a release declaring `lineage: pinned` (its record's `lineage`) moves
    only to a release of that package, signed by the same publisher: another package or a `bundle` is
    `409 OUTSIDE_LINEAGE`, an older release `409 LINEAGE_OLDER_RELEASE`, before the step-up. With
    `moveLineage: true` an owner or admin of the app's organization (never an operator, an upgrade key,
    an auto-update or a publisher) moves it to a release of another package it may use: the update is
    red (`movesLineage`), the step-up statement names the target package, version and signer, the pin is
    re-targeted to it from then on (versions of unrelated packages are not compared), and below cluster
    version 1.0.2 it is `409 FEATURE_NOT_ACTIVE`. Where the policy asks for a second approver, the first
    approval names the same package and version (`POST /apps/{app}/upgrade-approvals`). A restore point
    is taken first, the week's way back (`POST /apps/{app}/undo`); where none can be, `503
    RESTORE_POINT_NOT_TAKEN` and nothing ran, unless `withoutRestorePoint` says to go on without one.
    With `jointAccount`, a member acts for that joint account: the step-up is the member's approval of
    this exact request, and it goes through once enough members made it (`409 JOINT_APPROVALS_NEEDED`
    until then).

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppUpgradeBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, UpgradeApplied]]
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
    body: AppUpgradeBody,
) -> Optional[Union[Error, UpgradeApplied]]:
    r"""Upgrade an app instance

     To a release (`version`, of the app's own package unless `package` names another) or a `bundle`,
    code only: the state stays and is read by the new code. An owner or admin of the app's organization,
    whatever the package's manifest declares (`403 FORBIDDEN` for anyone else, before the step-up), with
    a step-up over `{ bundle, migrate, manifest }`; an upgrade key signs in place of it, and its account
    is judged the same. Where the release uses (`mode = \"create\"`) apps the instance lacks, the
    statement also names them (`adds`: by name, `{ package, version }`), and each is created and linked
    first, with organization access only, then the app moves. Every one of them, and what each creates
    in turn, is judged before the step-up (the owner's app quota for all of them, `429 QUOTA_EXCEEDED`;
    `400 UNIT_TOO_DEEP`; `409 USES_NOT_INSTALLED`; placement). One whose `init` fails is deleted with
    its link (`422 INIT_FAILED`), the app stays on its release, and a retry creates only those still
    missing; an upgrade key creates none (`403 FORBIDDEN`), and below cluster version 1.0.2 it is `409
    FEATURE_NOT_ACTIVE`, both before the step-up. A refused or failed upgrade leaves the app on its
    release and answers `422 UPGRADE_FAILED` with the app log's error in `details`
    (`MigrationsNotSupported` when `migrate` is named: there are no migrations in this version). `error`
    is the app log's error value (`null` when it ran), free-form: the app's own. An instance created
    from a deployment moves only to the release its deployment offers for its package (naming no version
    accepts that offer): another version, another package or a `bundle` is `409 OUTSIDE_DEPLOYMENT`,
    before the step-up. Where the app's policy asks for a second approver, an update the log cannot
    classify (a part's release no longer installed) is classified `red` (`unclassified`) and needs the
    second approver. An instance of a release declaring `lineage: pinned` (its record's `lineage`) moves
    only to a release of that package, signed by the same publisher: another package or a `bundle` is
    `409 OUTSIDE_LINEAGE`, an older release `409 LINEAGE_OLDER_RELEASE`, before the step-up. With
    `moveLineage: true` an owner or admin of the app's organization (never an operator, an upgrade key,
    an auto-update or a publisher) moves it to a release of another package it may use: the update is
    red (`movesLineage`), the step-up statement names the target package, version and signer, the pin is
    re-targeted to it from then on (versions of unrelated packages are not compared), and below cluster
    version 1.0.2 it is `409 FEATURE_NOT_ACTIVE`. Where the policy asks for a second approver, the first
    approval names the same package and version (`POST /apps/{app}/upgrade-approvals`). A restore point
    is taken first, the week's way back (`POST /apps/{app}/undo`); where none can be, `503
    RESTORE_POINT_NOT_TAKEN` and nothing ran, unless `withoutRestorePoint` says to go on without one.
    With `jointAccount`, a member acts for that joint account: the step-up is the member's approval of
    this exact request, and it goes through once enough members made it (`409 JOINT_APPROVALS_NEEDED`
    until then).

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppUpgradeBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, UpgradeApplied]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
