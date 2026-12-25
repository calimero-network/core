from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.secret_limits import SecretLimits


T = TypeVar("T", bound="OperatorSecretView")


@_attrs_define
class OperatorSecretView:
    """An operator's secret, never its value: its fingerprint (the first 16 hex digits of the value's SHA-256), when it was
    set (Unix seconds), the packages, signers and hosts it is scoped to, and the instances it is granted to (`app:<id>`,
    `org:<id>`, `deployment:<id>`; none: no instance gets it).

        Attributes:
            name (str):
            fingerprint (str):
            set_at (int):
            packages (list[str]):
            signers (list[str]):
            hosts (list[str]):
            grants (list[str]):
            limits (Union[Unset, SecretLimits]): The operator's monthly ceiling on one of its secrets, per grantee (each
                instance and each organization it grants) in `total` over every grantee and instance it reached, whatever grant
                reached it, and in `perOrg` for each organization whose instances it reached, whatever grant reached them, reset
                when the UTC month turns: `requests`, the requests the node sent carrying it; `units`, by pattern (a unit's
                name, or a prefix ending in `*`; at most 16), what the runs that carried it reported with `env::usage`. Unit
                limits need a request limit beside them, per grantee, in `total` and in `perOrg`: units are the app's word,
                requests the node's count. Reached, a request that would carry the secret is refused `SecretLimitReached` and
                the secret is not attached.
    """

    name: str
    fingerprint: str
    set_at: int
    packages: list[str]
    signers: list[str]
    hosts: list[str]
    grants: list[str]
    limits: Union[Unset, "SecretLimits"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.secret_limits import SecretLimits

        name = self.name

        fingerprint = self.fingerprint

        set_at = self.set_at

        packages = self.packages

        signers = self.signers

        hosts = self.hosts

        grants = self.grants

        limits: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.limits, Unset):
            limits = self.limits.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "name": name,
                "fingerprint": fingerprint,
                "setAt": set_at,
                "packages": packages,
                "signers": signers,
                "hosts": hosts,
                "grants": grants,
            }
        )
        if limits is not UNSET:
            field_dict["limits"] = limits

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.secret_limits import SecretLimits

        d = dict(src_dict)
        name = d.pop("name")

        fingerprint = d.pop("fingerprint")

        set_at = d.pop("setAt")

        packages = cast(list[str], d.pop("packages"))

        signers = cast(list[str], d.pop("signers"))

        hosts = cast(list[str], d.pop("hosts"))

        grants = cast(list[str], d.pop("grants"))

        _limits = d.pop("limits", UNSET)
        limits: Union[Unset, SecretLimits]
        if isinstance(_limits, Unset):
            limits = UNSET
        else:
            limits = SecretLimits.from_dict(_limits)

        operator_secret_view = cls(
            name=name,
            fingerprint=fingerprint,
            set_at=set_at,
            packages=packages,
            signers=signers,
            hosts=hosts,
            grants=grants,
            limits=limits,
        )

        operator_secret_view.additional_properties = d
        return operator_secret_view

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
