from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.capability_card_file_grants_item import CapabilityCardFileGrantsItem
from ..types import UNSET, Unset
from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.capability_card_members_type_0 import CapabilityCardMembersType0


T = TypeVar("T", bound="CapabilityCard")


@_attrs_define
class CapabilityCard:
    """`GET /packages/{package}/{version}/capabilities`: a release's capability card (the release, its signer, outbound
    prefixes, the origins its page may connect to (`connect`), secrets, `uses`, `fileGrants` (`export` when its runs may
    grant a caller the export of a file), `publicViews` (the views it serves to anyone) and ABI, as the consent page
    shows each side of an upgrade), and where an instance of it could send data (`null`: a member release is not
    installed here).

        Attributes:
            package (str):
            version (str):
            service (Union[None, str]):
            bundle (str):
            mpk (str):
            manifest_hash (str):
            signer (str):
            name (Union[None, str]):
            author (Union[None, str]):
            outbound (list[str]):
            secrets (Any): Free-form JSON: its shape is not this API's (see the description around it for whose it is).
            secret_bindings (list[str]):
            uses (Any): Free-form JSON: its shape is not this API's (see the description around it for whose it is).
            abi (Any): Free-form JSON: its shape is not this API's (see the description around it for whose it is).
            destinations (Union[None, list[str]]):
            members (Union['CapabilityCardMembersType0', None]):
            connect (Union[Unset, list[str]]):
            file_grants (Union[Unset, list[CapabilityCardFileGrantsItem]]):
            bytes_egress (Union[Unset, bool]):
            public_views (Union[Unset, list[str]]):
    """

    package: str
    version: str
    service: Union[None, str]
    bundle: str
    mpk: str
    manifest_hash: str
    signer: str
    name: Union[None, str]
    author: Union[None, str]
    outbound: list[str]
    secrets: Any
    secret_bindings: list[str]
    uses: Any
    abi: Any
    destinations: Union[None, list[str]]
    members: Union["CapabilityCardMembersType0", None]
    connect: Union[Unset, list[str]] = UNSET
    file_grants: Union[Unset, list[CapabilityCardFileGrantsItem]] = UNSET
    bytes_egress: Union[Unset, bool] = UNSET
    public_views: Union[Unset, list[str]] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.capability_card_members_type_0 import CapabilityCardMembersType0

        package = self.package

        version = self.version

        service: Union[None, str]
        service = self.service

        bundle = self.bundle

        mpk = self.mpk

        manifest_hash = self.manifest_hash

        signer = self.signer

        name: Union[None, str]
        name = self.name

        author: Union[None, str]
        author = self.author

        outbound = self.outbound

        secrets = self.secrets

        secret_bindings = self.secret_bindings

        uses = self.uses

        abi = self.abi

        destinations: Union[None, list[str]]
        if isinstance(self.destinations, list):
            destinations = self.destinations

        else:
            destinations = self.destinations

        members: Union[None, dict[str, Any]]
        if isinstance(self.members, CapabilityCardMembersType0):
            members = self.members.to_dict()
        else:
            members = self.members

        connect: Union[Unset, list[str]] = UNSET
        if not isinstance(self.connect, Unset):
            connect = self.connect

        file_grants: Union[Unset, list[str]] = UNSET
        if not isinstance(self.file_grants, Unset):
            file_grants = []
            for file_grants_item_data in self.file_grants:
                file_grants_item = file_grants_item_data.value
                file_grants.append(file_grants_item)

        bytes_egress = self.bytes_egress

        public_views: Union[Unset, list[str]] = UNSET
        if not isinstance(self.public_views, Unset):
            public_views = self.public_views

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package": package,
                "version": version,
                "service": service,
                "bundle": bundle,
                "mpk": mpk,
                "manifestHash": manifest_hash,
                "signer": signer,
                "name": name,
                "author": author,
                "outbound": outbound,
                "secrets": secrets,
                "secretBindings": secret_bindings,
                "uses": uses,
                "abi": abi,
                "destinations": destinations,
                "members": members,
            }
        )
        if connect is not UNSET:
            field_dict["connect"] = connect
        if file_grants is not UNSET:
            field_dict["fileGrants"] = file_grants
        if bytes_egress is not UNSET:
            field_dict["bytesEgress"] = bytes_egress
        if public_views is not UNSET:
            field_dict["publicViews"] = public_views

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.capability_card_members_type_0 import CapabilityCardMembersType0

        d = dict(src_dict)
        package = d.pop("package")

        version = d.pop("version")

        def _parse_service(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        service = _parse_service(d.pop("service"))

        bundle = d.pop("bundle")

        mpk = d.pop("mpk")

        manifest_hash = d.pop("manifestHash")

        signer = d.pop("signer")

        def _parse_name(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        name = _parse_name(d.pop("name"))

        def _parse_author(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        author = _parse_author(d.pop("author"))

        outbound = cast(list[str], d.pop("outbound"))

        secrets = d.pop("secrets")

        secret_bindings = cast(list[str], d.pop("secretBindings"))

        uses = d.pop("uses")

        abi = d.pop("abi")

        def _parse_destinations(data: object) -> Union[None, list[str]]:
            if data is None:
                return data
            try:
                if not isinstance(data, list):
                    raise TypeError()
                destinations_type_0 = cast(list[str], data)

                return destinations_type_0
            except:  # noqa: E722
                pass
            return cast(Union[None, list[str]], data)

        destinations = _parse_destinations(d.pop("destinations"))

        def _parse_members(data: object) -> Union["CapabilityCardMembersType0", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                members_type_0 = CapabilityCardMembersType0.from_dict(data)

                return members_type_0
            except:  # noqa: E722
                pass
            return cast(Union["CapabilityCardMembersType0", None], data)

        members = _parse_members(d.pop("members"))

        connect = cast(list[str], d.pop("connect", UNSET))

        file_grants = []
        _file_grants = d.pop("fileGrants", UNSET)
        for file_grants_item_data in _file_grants or []:
            file_grants_item = CapabilityCardFileGrantsItem(file_grants_item_data)

            file_grants.append(file_grants_item)

        bytes_egress = d.pop("bytesEgress", UNSET)

        public_views = cast(list[str], d.pop("publicViews", UNSET))

        capability_card = cls(
            package=package,
            version=version,
            service=service,
            bundle=bundle,
            mpk=mpk,
            manifest_hash=manifest_hash,
            signer=signer,
            name=name,
            author=author,
            outbound=outbound,
            secrets=secrets,
            secret_bindings=secret_bindings,
            uses=uses,
            abi=abi,
            destinations=destinations,
            members=members,
            connect=connect,
            file_grants=file_grants,
            bytes_egress=bytes_egress,
            public_views=public_views,
        )

        capability_card.additional_properties = d
        return capability_card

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
