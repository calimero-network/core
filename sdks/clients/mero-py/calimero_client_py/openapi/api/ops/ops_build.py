from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.error import Error
from ...models.ops_build_body import OpsBuildBody
from ...models.state_built import StateBuilt
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: OpsBuildBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/ops/apps/{app}/build".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, StateBuilt]]:
    if response.status_code == 200:
        response_200 = StateBuilt.from_dict(response.json())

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

    if response.status_code == 503:
        response_503 = Error.from_dict(response.json())

        return response_503

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, StateBuilt]]:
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
    body: OpsBuildBody,
) -> Response[Union[Error, StateBuilt]]:
    """Build the state an app had at a minute

     From the full copies and packs in the receiving node's `--backup-dir`, never relayed to another;
    `409 NO_BACKUP_DIR` without one, `404 BACKUP_NOT_FOUND` where no such file of the app is there.
    `minute` is a Unix minute (seconds since the epoch, divided by 60): the state is the one after the
    last entry of that minute. `founding` names the founding of the cluster it is of, needed where files
    of more than one are at hand (`409 FOUNDING_NOT_CLEAR`, whose `details` name them). A state the
    replicas are not known to have agreed on is refused `409 NOT_PROVEN` unless `unproven` is sent.
    `broughtBack` names a request whose uploaded backups were brought back into `{backup-dir}/.brought-
    back/{id}/`: the state is built from those alone, once they are all there for this app and minute,
    else `409 NOT_BROUGHT_BACK`. The app runs on meanwhile. Answers once the state is built, and goes on
    when the caller goes away (`GET` then says how it went); one is built at a time on a node, another
    is refused `409 BUILD_IN_PROGRESS`. The state is kept on that node for `restoreFilesKeptHours` (`GET /ops/quotas`; a
    day by default), for `POST
    /ops/apps/{app}/restore { built }`.

    **Who:** the ops token.

    Args:
        app (str):
        body (OpsBuildBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, StateBuilt]]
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
    body: OpsBuildBody,
) -> Optional[Union[Error, StateBuilt]]:
    """Build the state an app had at a minute

     From the full copies and packs in the receiving node's `--backup-dir`, never relayed to another;
    `409 NO_BACKUP_DIR` without one, `404 BACKUP_NOT_FOUND` where no such file of the app is there.
    `minute` is a Unix minute (seconds since the epoch, divided by 60): the state is the one after the
    last entry of that minute. `founding` names the founding of the cluster it is of, needed where files
    of more than one are at hand (`409 FOUNDING_NOT_CLEAR`, whose `details` name them). A state the
    replicas are not known to have agreed on is refused `409 NOT_PROVEN` unless `unproven` is sent.
    `broughtBack` names a request whose uploaded backups were brought back into `{backup-dir}/.brought-
    back/{id}/`: the state is built from those alone, once they are all there for this app and minute,
    else `409 NOT_BROUGHT_BACK`. The app runs on meanwhile. Answers once the state is built, and goes on
    when the caller goes away (`GET` then says how it went); one is built at a time on a node, another
    is refused `409 BUILD_IN_PROGRESS`. The state is kept on that node for `restoreFilesKeptHours` (`GET /ops/quotas`; a
    day by default), for `POST
    /ops/apps/{app}/restore { built }`.

    **Who:** the ops token.

    Args:
        app (str):
        body (OpsBuildBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, StateBuilt]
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
    body: OpsBuildBody,
) -> Response[Union[Error, StateBuilt]]:
    """Build the state an app had at a minute

     From the full copies and packs in the receiving node's `--backup-dir`, never relayed to another;
    `409 NO_BACKUP_DIR` without one, `404 BACKUP_NOT_FOUND` where no such file of the app is there.
    `minute` is a Unix minute (seconds since the epoch, divided by 60): the state is the one after the
    last entry of that minute. `founding` names the founding of the cluster it is of, needed where files
    of more than one are at hand (`409 FOUNDING_NOT_CLEAR`, whose `details` name them). A state the
    replicas are not known to have agreed on is refused `409 NOT_PROVEN` unless `unproven` is sent.
    `broughtBack` names a request whose uploaded backups were brought back into `{backup-dir}/.brought-
    back/{id}/`: the state is built from those alone, once they are all there for this app and minute,
    else `409 NOT_BROUGHT_BACK`. The app runs on meanwhile. Answers once the state is built, and goes on
    when the caller goes away (`GET` then says how it went); one is built at a time on a node, another
    is refused `409 BUILD_IN_PROGRESS`. The state is kept on that node for `restoreFilesKeptHours` (`GET /ops/quotas`; a
    day by default), for `POST
    /ops/apps/{app}/restore { built }`.

    **Who:** the ops token.

    Args:
        app (str):
        body (OpsBuildBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, StateBuilt]]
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
    body: OpsBuildBody,
) -> Optional[Union[Error, StateBuilt]]:
    """Build the state an app had at a minute

     From the full copies and packs in the receiving node's `--backup-dir`, never relayed to another;
    `409 NO_BACKUP_DIR` without one, `404 BACKUP_NOT_FOUND` where no such file of the app is there.
    `minute` is a Unix minute (seconds since the epoch, divided by 60): the state is the one after the
    last entry of that minute. `founding` names the founding of the cluster it is of, needed where files
    of more than one are at hand (`409 FOUNDING_NOT_CLEAR`, whose `details` name them). A state the
    replicas are not known to have agreed on is refused `409 NOT_PROVEN` unless `unproven` is sent.
    `broughtBack` names a request whose uploaded backups were brought back into `{backup-dir}/.brought-
    back/{id}/`: the state is built from those alone, once they are all there for this app and minute,
    else `409 NOT_BROUGHT_BACK`. The app runs on meanwhile. Answers once the state is built, and goes on
    when the caller goes away (`GET` then says how it went); one is built at a time on a node, another
    is refused `409 BUILD_IN_PROGRESS`. The state is kept on that node for `restoreFilesKeptHours` (`GET /ops/quotas`; a
    day by default), for `POST
    /ops/apps/{app}/restore { built }`.

    **Who:** the ops token.

    Args:
        app (str):
        body (OpsBuildBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, StateBuilt]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
