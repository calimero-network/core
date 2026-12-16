from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast, Union

T = TypeVar("T", bound="PendingKeyChange")


@_attrs_define
class PendingKeyChange:
    """A rotation (`publicKey`) or removal (`null`) of an organization's recovery key under way: the owner who started it,
    when, and when it may finish (Unix seconds).

        Attributes:
            public_key (Union[None, str]):
            by (str):
            started_at (int):
            ready_at (int):
    """

    public_key: Union[None, str]
    by: str
    started_at: int
    ready_at: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        public_key: Union[None, str]
        public_key = self.public_key

        by = self.by

        started_at = self.started_at

        ready_at = self.ready_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "publicKey": public_key,
                "by": by,
                "startedAt": started_at,
                "readyAt": ready_at,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)

        def _parse_public_key(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        public_key = _parse_public_key(d.pop("publicKey"))

        by = d.pop("by")

        started_at = d.pop("startedAt")

        ready_at = d.pop("readyAt")

        pending_key_change = cls(
            public_key=public_key,
            by=by,
            started_at=started_at,
            ready_at=ready_at,
        )

        pending_key_change.additional_properties = d
        return pending_key_change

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
