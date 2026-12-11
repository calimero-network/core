from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.consent_result_outcome_links import ConsentResultOutcomeLinks


T = TypeVar("T", bound="ConsentResultOutcome")


@_attrs_define
class ConsentResultOutcome:
    """
    Attributes:
        org_id (Union[Unset, str]):
        team_id (Union[Unset, str]):
        token (Union[Unset, str]):
        org (Union[Unset, str]):
        name (Union[Unset, str]):
        apps (Union[Unset, list[str]]):
        app_id (Union[Unset, str]):
        links (Union[Unset, ConsentResultOutcomeLinks]):
        app (Union[Unset, str]):
        link (Union[Unset, str]):
        on (Union[Unset, bool]):
    """

    org_id: Union[Unset, str] = UNSET
    team_id: Union[Unset, str] = UNSET
    token: Union[Unset, str] = UNSET
    org: Union[Unset, str] = UNSET
    name: Union[Unset, str] = UNSET
    apps: Union[Unset, list[str]] = UNSET
    app_id: Union[Unset, str] = UNSET
    links: Union[Unset, "ConsentResultOutcomeLinks"] = UNSET
    app: Union[Unset, str] = UNSET
    link: Union[Unset, str] = UNSET
    on: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.consent_result_outcome_links import ConsentResultOutcomeLinks

        org_id = self.org_id

        team_id = self.team_id

        token = self.token

        org = self.org

        name = self.name

        apps: Union[Unset, list[str]] = UNSET
        if not isinstance(self.apps, Unset):
            apps = self.apps

        app_id = self.app_id

        links: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.links, Unset):
            links = self.links.to_dict()

        app = self.app

        link = self.link

        on = self.on

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if org_id is not UNSET:
            field_dict["orgId"] = org_id
        if team_id is not UNSET:
            field_dict["teamId"] = team_id
        if token is not UNSET:
            field_dict["token"] = token
        if org is not UNSET:
            field_dict["org"] = org
        if name is not UNSET:
            field_dict["name"] = name
        if apps is not UNSET:
            field_dict["apps"] = apps
        if app_id is not UNSET:
            field_dict["appId"] = app_id
        if links is not UNSET:
            field_dict["links"] = links
        if app is not UNSET:
            field_dict["app"] = app
        if link is not UNSET:
            field_dict["link"] = link
        if on is not UNSET:
            field_dict["on"] = on

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.consent_result_outcome_links import ConsentResultOutcomeLinks

        d = dict(src_dict)
        org_id = d.pop("orgId", UNSET)

        team_id = d.pop("teamId", UNSET)

        token = d.pop("token", UNSET)

        org = d.pop("org", UNSET)

        name = d.pop("name", UNSET)

        apps = cast(list[str], d.pop("apps", UNSET))

        app_id = d.pop("appId", UNSET)

        _links = d.pop("links", UNSET)
        links: Union[Unset, ConsentResultOutcomeLinks]
        if isinstance(_links, Unset):
            links = UNSET
        else:
            links = ConsentResultOutcomeLinks.from_dict(_links)

        app = d.pop("app", UNSET)

        link = d.pop("link", UNSET)

        on = d.pop("on", UNSET)

        consent_result_outcome = cls(
            org_id=org_id,
            team_id=team_id,
            token=token,
            org=org,
            name=name,
            apps=apps,
            app_id=app_id,
            links=links,
            app=app,
            link=link,
            on=on,
        )

        consent_result_outcome.additional_properties = d
        return consent_result_outcome

    @property
    def additional_keys(self) -> list[str]:
        return list(self.additional_properties.keys())

    def __getitem__(self, key: str) -> Any:
        return self.additional_properties[key]

    def __setitem__(self, key: str, value: Any) -> None:
        self.additional_properties[key] = value

    def __delitem__(self, key: str) -> None:
        del self.additional_properties[key]

    def __contains__(self, key: str) -> bool:
        return key in self.additional_properties
