from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.app_method_json_body import AppMethodJsonBody
from ...models.error import Error
from ...models.method_result import MethodResult
from ...types import File, FileTypes
from ...types import UNSET, Unset
from io import BytesIO
from typing import cast
from typing import Union


def _get_kwargs(
    app: str,
    method: str,
    *,
    body: Union[
        AppMethodJsonBody,
        File,
    ],
    x_calimero_args: Union[Unset, str] = UNSET,
    idempotency_key: Union[Unset, str] = UNSET,
) -> dict[str, Any]:
    headers: dict[str, Any] = {}
    if not isinstance(x_calimero_args, Unset):
        headers["x-calimero-args"] = x_calimero_args

    if not isinstance(idempotency_key, Unset):
        headers["idempotency-key"] = idempotency_key

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/apps/{app}/methods/{method}".format(
            app=app,
            method=method,
        ),
    }

    if isinstance(body, AppMethodJsonBody):
        _kwargs["json"] = body.to_dict()

        headers["Content-Type"] = "application/json"
    if isinstance(body, File):
        _kwargs["content"] = body.payload

        headers["Content-Type"] = "application/octet-stream"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[Error, MethodResult]]:
    if response.status_code == 200:
        response_200 = MethodResult.from_dict(response.json())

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
) -> Response[Union[Error, MethodResult]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    app: str,
    method: str,
    *,
    client: AuthenticatedClient,
    body: Union[
        AppMethodJsonBody,
        File,
    ],
    x_calimero_args: Union[Unset, str] = UNSET,
    idempotency_key: Union[Unset, str] = UNSET,
) -> Response[Union[Error, MethodResult]]:
    """Call a method by its path

     The body of `/intents` or `/views` without `method`, which the path names, as the app's OpenAPI
    document lists it: a view the running bundle's ABI declares (without `confirm`) is answered as
    `/views`, anything else as `/intents`, with that route's gate, step-up and limits. Retry-safe as a
    view always, as a call with `idempotencyKey`. `args`, `result` and each event's `data` are the app's
    own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them.
    A body of any media type but JSON is the call's byte body, up to 16 MiB: a method marked
    `acceptsBody` in the ABI takes it (any other is `400 NO_BODY_EXPECTED`, a view included), the node
    stores it as a file of the app, charged to the app's payer, on a majority of its replicas before the
    method runs, and `bytes.body` answers the file's id in that run. The args go in the `X-Calimero-
    Args` header (base64url JSON, at most 8 KiB; `400 BAD_ARGS_HEADER`) and the idempotency key in
    `Idempotency-Key`. A body no majority took is `503 BYTES_UNAVAILABLE` with `Retry-After`: nothing is
    logged and the key is not spent. A key already spent answers only the body it was spent on: another
    body, or none, is `409 KEY_BODY_MISMATCH`. A body the method does not store is collected as an
    unreferenced file is, and each such body counts as at least 16 MiB: an account whose bodies no call
    kept came to 256 MiB in the last day, per app, is refused another, as is any account once the app's
    came to 4 GiB: `429 TOO_MANY_UNUSED_BODIES`. A view that answers a stream is answered as `/views`
    does.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account). **Step-up:** when the
    method is a `confirm` method of the app's ABI, answers `412 CONFIRM_REQUIRED` first; send the same
    request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        method (str):
        x_calimero_args (Union[Unset, str]):
        idempotency_key (Union[Unset, str]):
        body (AppMethodJsonBody):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, MethodResult]]
    """

    kwargs = _get_kwargs(
        app=app,
        method=method,
        body=body,
        x_calimero_args=x_calimero_args,
        idempotency_key=idempotency_key,
    )

    response = client.get_httpx_client().request(
        **kwargs,
    )

    return _build_response(client=client, response=response)


def sync(
    app: str,
    method: str,
    *,
    client: AuthenticatedClient,
    body: Union[
        AppMethodJsonBody,
        File,
    ],
    x_calimero_args: Union[Unset, str] = UNSET,
    idempotency_key: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, MethodResult]]:
    """Call a method by its path

     The body of `/intents` or `/views` without `method`, which the path names, as the app's OpenAPI
    document lists it: a view the running bundle's ABI declares (without `confirm`) is answered as
    `/views`, anything else as `/intents`, with that route's gate, step-up and limits. Retry-safe as a
    view always, as a call with `idempotencyKey`. `args`, `result` and each event's `data` are the app's
    own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them.
    A body of any media type but JSON is the call's byte body, up to 16 MiB: a method marked
    `acceptsBody` in the ABI takes it (any other is `400 NO_BODY_EXPECTED`, a view included), the node
    stores it as a file of the app, charged to the app's payer, on a majority of its replicas before the
    method runs, and `bytes.body` answers the file's id in that run. The args go in the `X-Calimero-
    Args` header (base64url JSON, at most 8 KiB; `400 BAD_ARGS_HEADER`) and the idempotency key in
    `Idempotency-Key`. A body no majority took is `503 BYTES_UNAVAILABLE` with `Retry-After`: nothing is
    logged and the key is not spent. A key already spent answers only the body it was spent on: another
    body, or none, is `409 KEY_BODY_MISMATCH`. A body the method does not store is collected as an
    unreferenced file is, and each such body counts as at least 16 MiB: an account whose bodies no call
    kept came to 256 MiB in the last day, per app, is refused another, as is any account once the app's
    came to 4 GiB: `429 TOO_MANY_UNUSED_BODIES`. A view that answers a stream is answered as `/views`
    does.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account). **Step-up:** when the
    method is a `confirm` method of the app's ABI, answers `412 CONFIRM_REQUIRED` first; send the same
    request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        method (str):
        x_calimero_args (Union[Unset, str]):
        idempotency_key (Union[Unset, str]):
        body (AppMethodJsonBody):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, MethodResult]
    """

    return sync_detailed(
        app=app,
        method=method,
        client=client,
        body=body,
        x_calimero_args=x_calimero_args,
        idempotency_key=idempotency_key,
    ).parsed


async def asyncio_detailed(
    app: str,
    method: str,
    *,
    client: AuthenticatedClient,
    body: Union[
        AppMethodJsonBody,
        File,
    ],
    x_calimero_args: Union[Unset, str] = UNSET,
    idempotency_key: Union[Unset, str] = UNSET,
) -> Response[Union[Error, MethodResult]]:
    """Call a method by its path

     The body of `/intents` or `/views` without `method`, which the path names, as the app's OpenAPI
    document lists it: a view the running bundle's ABI declares (without `confirm`) is answered as
    `/views`, anything else as `/intents`, with that route's gate, step-up and limits. Retry-safe as a
    view always, as a call with `idempotencyKey`. `args`, `result` and each event's `data` are the app's
    own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them.
    A body of any media type but JSON is the call's byte body, up to 16 MiB: a method marked
    `acceptsBody` in the ABI takes it (any other is `400 NO_BODY_EXPECTED`, a view included), the node
    stores it as a file of the app, charged to the app's payer, on a majority of its replicas before the
    method runs, and `bytes.body` answers the file's id in that run. The args go in the `X-Calimero-
    Args` header (base64url JSON, at most 8 KiB; `400 BAD_ARGS_HEADER`) and the idempotency key in
    `Idempotency-Key`. A body no majority took is `503 BYTES_UNAVAILABLE` with `Retry-After`: nothing is
    logged and the key is not spent. A key already spent answers only the body it was spent on: another
    body, or none, is `409 KEY_BODY_MISMATCH`. A body the method does not store is collected as an
    unreferenced file is, and each such body counts as at least 16 MiB: an account whose bodies no call
    kept came to 256 MiB in the last day, per app, is refused another, as is any account once the app's
    came to 4 GiB: `429 TOO_MANY_UNUSED_BODIES`. A view that answers a stream is answered as `/views`
    does.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account). **Step-up:** when the
    method is a `confirm` method of the app's ABI, answers `412 CONFIRM_REQUIRED` first; send the same
    request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        method (str):
        x_calimero_args (Union[Unset, str]):
        idempotency_key (Union[Unset, str]):
        body (AppMethodJsonBody):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[Error, MethodResult]]
    """

    kwargs = _get_kwargs(
        app=app,
        method=method,
        body=body,
        x_calimero_args=x_calimero_args,
        idempotency_key=idempotency_key,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    app: str,
    method: str,
    *,
    client: AuthenticatedClient,
    body: Union[
        AppMethodJsonBody,
        File,
    ],
    x_calimero_args: Union[Unset, str] = UNSET,
    idempotency_key: Union[Unset, str] = UNSET,
) -> Optional[Union[Error, MethodResult]]:
    """Call a method by its path

     The body of `/intents` or `/views` without `method`, which the path names, as the app's OpenAPI
    document lists it: a view the running bundle's ABI declares (without `confirm`) is answered as
    `/views`, anything else as `/intents`, with that route's gate, step-up and limits. Retry-safe as a
    view always, as a call with `idempotencyKey`. `args`, `result` and each event's `data` are the app's
    own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them.
    A body of any media type but JSON is the call's byte body, up to 16 MiB: a method marked
    `acceptsBody` in the ABI takes it (any other is `400 NO_BODY_EXPECTED`, a view included), the node
    stores it as a file of the app, charged to the app's payer, on a majority of its replicas before the
    method runs, and `bytes.body` answers the file's id in that run. The args go in the `X-Calimero-
    Args` header (base64url JSON, at most 8 KiB; `400 BAD_ARGS_HEADER`) and the idempotency key in
    `Idempotency-Key`. A body no majority took is `503 BYTES_UNAVAILABLE` with `Retry-After`: nothing is
    logged and the key is not spent. A key already spent answers only the body it was spent on: another
    body, or none, is `409 KEY_BODY_MISMATCH`. A body the method does not store is collected as an
    unreferenced file is, and each such body counts as at least 16 MiB: an account whose bodies no call
    kept came to 256 MiB in the last day, per app, is refused another, as is any account once the app's
    came to 4 GiB: `429 TOO_MANY_UNUSED_BODIES`. A view that answers a stream is answered as `/views`
    does.

    **Who:** whoever the app's grants admit (`anyone`: any signed-in account). **Step-up:** when the
    method is a `confirm` method of the app's ABI, answers `412 CONFIRM_REQUIRED` first; send the same
    request again with `confirm`, a passkey assertion over `details.challenge`.

    Args:
        app (str):
        method (str):
        x_calimero_args (Union[Unset, str]):
        idempotency_key (Union[Unset, str]):
        body (AppMethodJsonBody):
        body (File):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[Error, MethodResult]
    """

    return (
        await asyncio_detailed(
            app=app,
            method=method,
            client=client,
            body=body,
            x_calimero_args=x_calimero_args,
            idempotency_key=idempotency_key,
        )
    ).parsed
