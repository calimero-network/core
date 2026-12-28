from http import HTTPStatus
from typing import Any, Optional, Union, cast

import httpx

from ...client import AuthenticatedClient, Client
from ...types import Response, UNSET
from ... import errors

from ...models.consent_page_create_body_type_0 import ConsentPageCreateBodyType0
from ...models.consent_page_create_body_type_1 import ConsentPageCreateBodyType1
from ...models.consent_page_create_body_type_10 import ConsentPageCreateBodyType10
from ...models.consent_page_create_body_type_11 import ConsentPageCreateBodyType11
from ...models.consent_page_create_body_type_12 import ConsentPageCreateBodyType12
from ...models.consent_page_create_body_type_13 import ConsentPageCreateBodyType13
from ...models.consent_page_create_body_type_14 import ConsentPageCreateBodyType14
from ...models.consent_page_create_body_type_15 import ConsentPageCreateBodyType15
from ...models.consent_page_create_body_type_16 import ConsentPageCreateBodyType16
from ...models.consent_page_create_body_type_17 import ConsentPageCreateBodyType17
from ...models.consent_page_create_body_type_18 import ConsentPageCreateBodyType18
from ...models.consent_page_create_body_type_19 import ConsentPageCreateBodyType19
from ...models.consent_page_create_body_type_2 import ConsentPageCreateBodyType2
from ...models.consent_page_create_body_type_20 import ConsentPageCreateBodyType20
from ...models.consent_page_create_body_type_21 import ConsentPageCreateBodyType21
from ...models.consent_page_create_body_type_22 import ConsentPageCreateBodyType22
from ...models.consent_page_create_body_type_23 import ConsentPageCreateBodyType23
from ...models.consent_page_create_body_type_24 import ConsentPageCreateBodyType24
from ...models.consent_page_create_body_type_25 import ConsentPageCreateBodyType25
from ...models.consent_page_create_body_type_3 import ConsentPageCreateBodyType3
from ...models.consent_page_create_body_type_4 import ConsentPageCreateBodyType4
from ...models.consent_page_create_body_type_5 import ConsentPageCreateBodyType5
from ...models.consent_page_create_body_type_6 import ConsentPageCreateBodyType6
from ...models.consent_page_create_body_type_7 import ConsentPageCreateBodyType7
from ...models.consent_page_create_body_type_8 import ConsentPageCreateBodyType8
from ...models.consent_page_create_body_type_9 import ConsentPageCreateBodyType9
from ...models.consent_request_made import ConsentRequestMade
from ...models.error import Error
from typing import cast
from typing import cast, Union


def _get_kwargs(
    *,
    body: Union[
        "ConsentPageCreateBodyType0",
        "ConsentPageCreateBodyType1",
        "ConsentPageCreateBodyType10",
        "ConsentPageCreateBodyType11",
        "ConsentPageCreateBodyType12",
        "ConsentPageCreateBodyType13",
        "ConsentPageCreateBodyType14",
        "ConsentPageCreateBodyType15",
        "ConsentPageCreateBodyType16",
        "ConsentPageCreateBodyType17",
        "ConsentPageCreateBodyType18",
        "ConsentPageCreateBodyType19",
        "ConsentPageCreateBodyType2",
        "ConsentPageCreateBodyType20",
        "ConsentPageCreateBodyType21",
        "ConsentPageCreateBodyType22",
        "ConsentPageCreateBodyType23",
        "ConsentPageCreateBodyType24",
        "ConsentPageCreateBodyType25",
        "ConsentPageCreateBodyType3",
        "ConsentPageCreateBodyType4",
        "ConsentPageCreateBodyType5",
        "ConsentPageCreateBodyType6",
        "ConsentPageCreateBodyType7",
        "ConsentPageCreateBodyType8",
        "ConsentPageCreateBodyType9",
    ],
) -> dict[str, Any]:
    headers: dict[str, Any] = {}

    _kwargs: dict[str, Any] = {
        "method": "post",
        "url": "/consent/requests",
    }

    _kwargs["json"]: dict[str, Any]
    if isinstance(body, ConsentPageCreateBodyType0):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType1):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType2):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType3):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType4):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType5):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType6):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType7):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType8):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType9):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType10):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType11):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType12):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType13):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType14):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType15):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType16):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType17):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType18):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType19):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType20):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType21):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType22):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType23):
        _kwargs["json"] = body.to_dict()
    elif isinstance(body, ConsentPageCreateBodyType24):
        _kwargs["json"] = body.to_dict()
    else:
        _kwargs["json"] = body.to_dict()

    headers["Content-Type"] = "application/json"

    _kwargs["headers"] = headers
    return _kwargs


def _parse_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Optional[Union[ConsentRequestMade, Error]]:
    if response.status_code == 200:
        response_200 = ConsentRequestMade.from_dict(response.json())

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

    if response.status_code == 421:
        response_421 = Error.from_dict(response.json())

        return response_421

    if response.status_code == 429:
        response_429 = Error.from_dict(response.json())

        return response_429

    if client.raise_on_unexpected_status:
        raise errors.UnexpectedStatus(response.status_code, response.content)
    else:
        return None


def _build_response(
    *, client: Union[AuthenticatedClient, Client], response: httpx.Response
) -> Response[Union[ConsentRequestMade, Error]]:
    return Response(
        status_code=HTTPStatus(response.status_code),
        content=response.content,
        headers=response.headers,
        parsed=_parse_response(client=client, response=response),
    )


def sync_detailed(
    *,
    client: AuthenticatedClient,
    body: Union[
        "ConsentPageCreateBodyType0",
        "ConsentPageCreateBodyType1",
        "ConsentPageCreateBodyType10",
        "ConsentPageCreateBodyType11",
        "ConsentPageCreateBodyType12",
        "ConsentPageCreateBodyType13",
        "ConsentPageCreateBodyType14",
        "ConsentPageCreateBodyType15",
        "ConsentPageCreateBodyType16",
        "ConsentPageCreateBodyType17",
        "ConsentPageCreateBodyType18",
        "ConsentPageCreateBodyType19",
        "ConsentPageCreateBodyType2",
        "ConsentPageCreateBodyType20",
        "ConsentPageCreateBodyType21",
        "ConsentPageCreateBodyType22",
        "ConsentPageCreateBodyType23",
        "ConsentPageCreateBodyType24",
        "ConsentPageCreateBodyType25",
        "ConsentPageCreateBodyType3",
        "ConsentPageCreateBodyType4",
        "ConsentPageCreateBodyType5",
        "ConsentPageCreateBodyType6",
        "ConsentPageCreateBodyType7",
        "ConsentPageCreateBodyType8",
        "ConsentPageCreateBodyType9",
    ],
) -> Response[Union[ConsentRequestMade, Error]]:
    """Ask the account's owner to approve

     From an app's frontend: an instance of a release or a deployment's offer (`install`: the install
    sheet, what gets created, where data can go and that updates wait for an approval; `outcome` names
    the `appId` and its `links`), an update policy (`updatePolicy`, an owner or admin of the
    organization), the node's updates page (`updates`, at `/updates/{request}`: the person unlocks it
    with their passkey, then it lists the updates waiting across the apps they approve and their
    organizations' policies), a release approval, an upgrade of its instance, outbound prefixes, a new
    organization, a new invite or joining with one, leaving an organization, a member's removal, role,
    teams or capabilities, an invite's revocation, an organization's name, its deletion, apps added to
    it (`addApps`, an admin's, of any packages the person may use, for an organization that has app
    teams: one approval gives each package its app team), defaults or all-apps grants, approved on the
    node's own consent page (`url`), which takes the passkey. What the approval made (`orgId`, an
    invite's `token`, the `org` joined, a rename's `{ orgId, name }`, a deletion's `apps`) is in
    `/consent/{request}/result`'s `outcome`. 64 KiB at most. The node's updates page reads root's mirror
    of each organization on every node, one that holds a copy included, so it can trail a membership
    change by the mirror's lag.

    **Who:** a passkey session (an API key is refused).

    Args:
        body (Union['ConsentPageCreateBodyType0', 'ConsentPageCreateBodyType1',
            'ConsentPageCreateBodyType10', 'ConsentPageCreateBodyType11',
            'ConsentPageCreateBodyType12', 'ConsentPageCreateBodyType13',
            'ConsentPageCreateBodyType14', 'ConsentPageCreateBodyType15',
            'ConsentPageCreateBodyType16', 'ConsentPageCreateBodyType17',
            'ConsentPageCreateBodyType18', 'ConsentPageCreateBodyType19',
            'ConsentPageCreateBodyType2', 'ConsentPageCreateBodyType20',
            'ConsentPageCreateBodyType21', 'ConsentPageCreateBodyType22',
            'ConsentPageCreateBodyType23', 'ConsentPageCreateBodyType24',
            'ConsentPageCreateBodyType25', 'ConsentPageCreateBodyType3', 'ConsentPageCreateBodyType4',
            'ConsentPageCreateBodyType5', 'ConsentPageCreateBodyType6', 'ConsentPageCreateBodyType7',
            'ConsentPageCreateBodyType8', 'ConsentPageCreateBodyType9']):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[ConsentRequestMade, Error]]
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
    body: Union[
        "ConsentPageCreateBodyType0",
        "ConsentPageCreateBodyType1",
        "ConsentPageCreateBodyType10",
        "ConsentPageCreateBodyType11",
        "ConsentPageCreateBodyType12",
        "ConsentPageCreateBodyType13",
        "ConsentPageCreateBodyType14",
        "ConsentPageCreateBodyType15",
        "ConsentPageCreateBodyType16",
        "ConsentPageCreateBodyType17",
        "ConsentPageCreateBodyType18",
        "ConsentPageCreateBodyType19",
        "ConsentPageCreateBodyType2",
        "ConsentPageCreateBodyType20",
        "ConsentPageCreateBodyType21",
        "ConsentPageCreateBodyType22",
        "ConsentPageCreateBodyType23",
        "ConsentPageCreateBodyType24",
        "ConsentPageCreateBodyType25",
        "ConsentPageCreateBodyType3",
        "ConsentPageCreateBodyType4",
        "ConsentPageCreateBodyType5",
        "ConsentPageCreateBodyType6",
        "ConsentPageCreateBodyType7",
        "ConsentPageCreateBodyType8",
        "ConsentPageCreateBodyType9",
    ],
) -> Optional[Union[ConsentRequestMade, Error]]:
    """Ask the account's owner to approve

     From an app's frontend: an instance of a release or a deployment's offer (`install`: the install
    sheet, what gets created, where data can go and that updates wait for an approval; `outcome` names
    the `appId` and its `links`), an update policy (`updatePolicy`, an owner or admin of the
    organization), the node's updates page (`updates`, at `/updates/{request}`: the person unlocks it
    with their passkey, then it lists the updates waiting across the apps they approve and their
    organizations' policies), a release approval, an upgrade of its instance, outbound prefixes, a new
    organization, a new invite or joining with one, leaving an organization, a member's removal, role,
    teams or capabilities, an invite's revocation, an organization's name, its deletion, apps added to
    it (`addApps`, an admin's, of any packages the person may use, for an organization that has app
    teams: one approval gives each package its app team), defaults or all-apps grants, approved on the
    node's own consent page (`url`), which takes the passkey. What the approval made (`orgId`, an
    invite's `token`, the `org` joined, a rename's `{ orgId, name }`, a deletion's `apps`) is in
    `/consent/{request}/result`'s `outcome`. 64 KiB at most. The node's updates page reads root's mirror
    of each organization on every node, one that holds a copy included, so it can trail a membership
    change by the mirror's lag.

    **Who:** a passkey session (an API key is refused).

    Args:
        body (Union['ConsentPageCreateBodyType0', 'ConsentPageCreateBodyType1',
            'ConsentPageCreateBodyType10', 'ConsentPageCreateBodyType11',
            'ConsentPageCreateBodyType12', 'ConsentPageCreateBodyType13',
            'ConsentPageCreateBodyType14', 'ConsentPageCreateBodyType15',
            'ConsentPageCreateBodyType16', 'ConsentPageCreateBodyType17',
            'ConsentPageCreateBodyType18', 'ConsentPageCreateBodyType19',
            'ConsentPageCreateBodyType2', 'ConsentPageCreateBodyType20',
            'ConsentPageCreateBodyType21', 'ConsentPageCreateBodyType22',
            'ConsentPageCreateBodyType23', 'ConsentPageCreateBodyType24',
            'ConsentPageCreateBodyType25', 'ConsentPageCreateBodyType3', 'ConsentPageCreateBodyType4',
            'ConsentPageCreateBodyType5', 'ConsentPageCreateBodyType6', 'ConsentPageCreateBodyType7',
            'ConsentPageCreateBodyType8', 'ConsentPageCreateBodyType9']):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[ConsentRequestMade, Error]
    """

    return sync_detailed(
        client=client,
        body=body,
    ).parsed


async def asyncio_detailed(
    *,
    client: AuthenticatedClient,
    body: Union[
        "ConsentPageCreateBodyType0",
        "ConsentPageCreateBodyType1",
        "ConsentPageCreateBodyType10",
        "ConsentPageCreateBodyType11",
        "ConsentPageCreateBodyType12",
        "ConsentPageCreateBodyType13",
        "ConsentPageCreateBodyType14",
        "ConsentPageCreateBodyType15",
        "ConsentPageCreateBodyType16",
        "ConsentPageCreateBodyType17",
        "ConsentPageCreateBodyType18",
        "ConsentPageCreateBodyType19",
        "ConsentPageCreateBodyType2",
        "ConsentPageCreateBodyType20",
        "ConsentPageCreateBodyType21",
        "ConsentPageCreateBodyType22",
        "ConsentPageCreateBodyType23",
        "ConsentPageCreateBodyType24",
        "ConsentPageCreateBodyType25",
        "ConsentPageCreateBodyType3",
        "ConsentPageCreateBodyType4",
        "ConsentPageCreateBodyType5",
        "ConsentPageCreateBodyType6",
        "ConsentPageCreateBodyType7",
        "ConsentPageCreateBodyType8",
        "ConsentPageCreateBodyType9",
    ],
) -> Response[Union[ConsentRequestMade, Error]]:
    """Ask the account's owner to approve

     From an app's frontend: an instance of a release or a deployment's offer (`install`: the install
    sheet, what gets created, where data can go and that updates wait for an approval; `outcome` names
    the `appId` and its `links`), an update policy (`updatePolicy`, an owner or admin of the
    organization), the node's updates page (`updates`, at `/updates/{request}`: the person unlocks it
    with their passkey, then it lists the updates waiting across the apps they approve and their
    organizations' policies), a release approval, an upgrade of its instance, outbound prefixes, a new
    organization, a new invite or joining with one, leaving an organization, a member's removal, role,
    teams or capabilities, an invite's revocation, an organization's name, its deletion, apps added to
    it (`addApps`, an admin's, of any packages the person may use, for an organization that has app
    teams: one approval gives each package its app team), defaults or all-apps grants, approved on the
    node's own consent page (`url`), which takes the passkey. What the approval made (`orgId`, an
    invite's `token`, the `org` joined, a rename's `{ orgId, name }`, a deletion's `apps`) is in
    `/consent/{request}/result`'s `outcome`. 64 KiB at most. The node's updates page reads root's mirror
    of each organization on every node, one that holds a copy included, so it can trail a membership
    change by the mirror's lag.

    **Who:** a passkey session (an API key is refused).

    Args:
        body (Union['ConsentPageCreateBodyType0', 'ConsentPageCreateBodyType1',
            'ConsentPageCreateBodyType10', 'ConsentPageCreateBodyType11',
            'ConsentPageCreateBodyType12', 'ConsentPageCreateBodyType13',
            'ConsentPageCreateBodyType14', 'ConsentPageCreateBodyType15',
            'ConsentPageCreateBodyType16', 'ConsentPageCreateBodyType17',
            'ConsentPageCreateBodyType18', 'ConsentPageCreateBodyType19',
            'ConsentPageCreateBodyType2', 'ConsentPageCreateBodyType20',
            'ConsentPageCreateBodyType21', 'ConsentPageCreateBodyType22',
            'ConsentPageCreateBodyType23', 'ConsentPageCreateBodyType24',
            'ConsentPageCreateBodyType25', 'ConsentPageCreateBodyType3', 'ConsentPageCreateBodyType4',
            'ConsentPageCreateBodyType5', 'ConsentPageCreateBodyType6', 'ConsentPageCreateBodyType7',
            'ConsentPageCreateBodyType8', 'ConsentPageCreateBodyType9']):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Response[Union[ConsentRequestMade, Error]]
    """

    kwargs = _get_kwargs(
        body=body,
    )

    response = await client.get_async_httpx_client().request(**kwargs)

    return _build_response(client=client, response=response)


async def asyncio(
    *,
    client: AuthenticatedClient,
    body: Union[
        "ConsentPageCreateBodyType0",
        "ConsentPageCreateBodyType1",
        "ConsentPageCreateBodyType10",
        "ConsentPageCreateBodyType11",
        "ConsentPageCreateBodyType12",
        "ConsentPageCreateBodyType13",
        "ConsentPageCreateBodyType14",
        "ConsentPageCreateBodyType15",
        "ConsentPageCreateBodyType16",
        "ConsentPageCreateBodyType17",
        "ConsentPageCreateBodyType18",
        "ConsentPageCreateBodyType19",
        "ConsentPageCreateBodyType2",
        "ConsentPageCreateBodyType20",
        "ConsentPageCreateBodyType21",
        "ConsentPageCreateBodyType22",
        "ConsentPageCreateBodyType23",
        "ConsentPageCreateBodyType24",
        "ConsentPageCreateBodyType25",
        "ConsentPageCreateBodyType3",
        "ConsentPageCreateBodyType4",
        "ConsentPageCreateBodyType5",
        "ConsentPageCreateBodyType6",
        "ConsentPageCreateBodyType7",
        "ConsentPageCreateBodyType8",
        "ConsentPageCreateBodyType9",
    ],
) -> Optional[Union[ConsentRequestMade, Error]]:
    """Ask the account's owner to approve

     From an app's frontend: an instance of a release or a deployment's offer (`install`: the install
    sheet, what gets created, where data can go and that updates wait for an approval; `outcome` names
    the `appId` and its `links`), an update policy (`updatePolicy`, an owner or admin of the
    organization), the node's updates page (`updates`, at `/updates/{request}`: the person unlocks it
    with their passkey, then it lists the updates waiting across the apps they approve and their
    organizations' policies), a release approval, an upgrade of its instance, outbound prefixes, a new
    organization, a new invite or joining with one, leaving an organization, a member's removal, role,
    teams or capabilities, an invite's revocation, an organization's name, its deletion, apps added to
    it (`addApps`, an admin's, of any packages the person may use, for an organization that has app
    teams: one approval gives each package its app team), defaults or all-apps grants, approved on the
    node's own consent page (`url`), which takes the passkey. What the approval made (`orgId`, an
    invite's `token`, the `org` joined, a rename's `{ orgId, name }`, a deletion's `apps`) is in
    `/consent/{request}/result`'s `outcome`. 64 KiB at most. The node's updates page reads root's mirror
    of each organization on every node, one that holds a copy included, so it can trail a membership
    change by the mirror's lag.

    **Who:** a passkey session (an API key is refused).

    Args:
        body (Union['ConsentPageCreateBodyType0', 'ConsentPageCreateBodyType1',
            'ConsentPageCreateBodyType10', 'ConsentPageCreateBodyType11',
            'ConsentPageCreateBodyType12', 'ConsentPageCreateBodyType13',
            'ConsentPageCreateBodyType14', 'ConsentPageCreateBodyType15',
            'ConsentPageCreateBodyType16', 'ConsentPageCreateBodyType17',
            'ConsentPageCreateBodyType18', 'ConsentPageCreateBodyType19',
            'ConsentPageCreateBodyType2', 'ConsentPageCreateBodyType20',
            'ConsentPageCreateBodyType21', 'ConsentPageCreateBodyType22',
            'ConsentPageCreateBodyType23', 'ConsentPageCreateBodyType24',
            'ConsentPageCreateBodyType25', 'ConsentPageCreateBodyType3', 'ConsentPageCreateBodyType4',
            'ConsentPageCreateBodyType5', 'ConsentPageCreateBodyType6', 'ConsentPageCreateBodyType7',
            'ConsentPageCreateBodyType8', 'ConsentPageCreateBodyType9']):

    Raises:
        errors.UnexpectedStatus: If the server returns an undocumented status code and Client.raise_on_unexpected_status is True.
        httpx.TimeoutException: If the request takes longer than Client.timeout.

    Returns:
        Union[ConsentRequestMade, Error]
    """

    return (
        await asyncio_detailed(
            client=client,
            body=body,
        )
    ).parsed
