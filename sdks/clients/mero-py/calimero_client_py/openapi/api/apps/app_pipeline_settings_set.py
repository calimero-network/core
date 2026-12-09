from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_pipeline_settings_set_body import AppPipelineSettingsSetBody
from ...models.error import Error
from ...models.pipeline_settings_set import PipelineSettingsSet
from typing import cast


def _get_kwargs(
    app: str,
    *,
    body: AppPipelineSettingsSetBody,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "put",
        "url": "/apps/{app}/pipeline-settings".format(
            app=app,
        ),
    }

    _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, PipelineSettingsSet]]:
    if response.status_code == 200:
        response_200 = PipelineSettingsSet.from_dict(response.json())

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

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[Error, PipelineSettingsSet]]:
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
    body: AppPipelineSettingsSetBody,
) -> Response[Union[Error, PipelineSettingsSet]]:
    """Set how long an app's pipeline results are kept

     Shortening it also releases results already older than the new value, at the next sweep; lengthening
    it keeps results not yet released. Input files keep their fixed 24 hours. The owner, or whoever
    manages the organization's apps, with a step-up over `{ resultDays }`. `400 BAD_RESULT_DAYS` outside
    1 to 90;

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppPipelineSettingsSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineSettingsSet]]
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
    body: AppPipelineSettingsSetBody,
) -> Optional[Union[Error, PipelineSettingsSet]]:
    """Set how long an app's pipeline results are kept

     Shortening it also releases results already older than the new value, at the next sweep; lengthening
    it keeps results not yet released. Input files keep their fixed 24 hours. The owner, or whoever
    manages the organization's apps, with a step-up over `{ resultDays }`. `400 BAD_RESULT_DAYS` outside
    1 to 90;

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppPipelineSettingsSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineSettingsSet]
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
    body: AppPipelineSettingsSetBody,
) -> Response[Union[Error, PipelineSettingsSet]]:
    """Set how long an app's pipeline results are kept

     Shortening it also releases results already older than the new value, at the next sweep; lengthening
    it keeps results not yet released. Input files keep their fixed 24 hours. The owner, or whoever
    manages the organization's apps, with a step-up over `{ resultDays }`. `400 BAD_RESULT_DAYS` outside
    1 to 90;

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppPipelineSettingsSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, PipelineSettingsSet]]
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
    body: AppPipelineSettingsSetBody,
) -> Optional[Union[Error, PipelineSettingsSet]]:
    """Set how long an app's pipeline results are kept

     Shortening it also releases results already older than the new value, at the next sweep; lengthening
    it keeps results not yet released. Input files keep their fixed 24 hours. The owner, or whoever
    manages the organization's apps, with a step-up over `{ resultDays }`. `400 BAD_RESULT_DAYS` outside
    1 to 90;

    **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers
    `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over
    `details.challenge`.

    Args:
        app (str):
        body (AppPipelineSettingsSetBody):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, PipelineSettingsSet]
    """

    return (
        await asyncio_detailed(
            app=app,
            client=client,
            body=body,
        )
    ).parsed
