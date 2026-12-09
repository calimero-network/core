from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.operator_secret_list_secrets import OperatorSecretListSecrets


T = TypeVar("T", bound="OperatorSecretList")


@_attrs_define
class OperatorSecretList:
    """`GET /ops/secrets`: the operator's secrets by name, never a value.

    Attributes:
        secrets (OperatorSecretListSecrets):
    """

    secrets: "OperatorSecretListSecrets"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_secret_list_secrets import OperatorSecretListSecrets

        secrets = self.secrets.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "secrets": secrets,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_secret_list_secrets import OperatorSecretListSecrets

        d = dict(src_dict)
        secrets = OperatorSecretListSecrets.from_dict(d.pop("secrets"))

        operator_secret_list = cls(
            secrets=secrets,
        )

        operator_secret_list.additional_properties = d
        return operator_secret_list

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
