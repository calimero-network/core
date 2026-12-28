from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

T = TypeVar("T", bound="DifferenceDecided")


@_attrs_define
class DifferenceDecided:
    """What `POST /ops/apps/{app}/digest-difference` answers: what was decided, the replicas of the app whose state was
    another there (`replace`), that nothing is proven by it (`proven`, always `false`), and what the operator does next
    (`next`).

        Attributes:
            app (str):
            group (int):
            index (Union[None, int]):
            right (Union[None, str]):
            replace (list[int]):
            proven (bool):
            next_ (str):
    """

    app: str
    group: int
    index: Union[None, int]
    right: Union[None, str]
    replace: list[int]
    proven: bool
    next_: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        app = self.app

        group = self.group

        index: Union[None, int]
        index = self.index

        right: Union[None, str]
        right = self.right

        replace = self.replace

        proven = self.proven

        next_ = self.next_

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "group": group,
                "index": index,
                "right": right,
                "replace": replace,
                "proven": proven,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        app = d.pop("app")

        group = d.pop("group")

        def _parse_index(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        index = _parse_index(d.pop("index"))

        def _parse_right(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        right = _parse_right(d.pop("right"))

        replace = cast(list[int], d.pop("replace"))

        proven = d.pop("proven")

        next_ = d.pop("next")

        difference_decided = cls(
            app=app,
            group=group,
            index=index,
            right=right,
            replace=replace,
            proven=proven,
            next_=next_,
        )

        difference_decided.additional_properties = d
        return difference_decided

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
