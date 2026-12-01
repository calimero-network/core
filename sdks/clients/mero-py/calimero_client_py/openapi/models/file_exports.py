from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.file_exports_exports_item import FileExportsExportsItem
    from ..models.file_exports_grants_type_0 import FileExportsGrantsType0


T = TypeVar("T", bound="FileExports")


@_attrs_define
class FileExports:
    """`GET /apps/{app}/files/exports`: the owner's switch of the app's file grants (none while never set: on) and its
    export log, oldest first: each export with a grant (`by` its holder, `count` 1) and each node's public reads of one
    file over a minute (`by` `public`).

        Attributes:
            grants (Union['FileExportsGrantsType0', None]):
            exports (list['FileExportsExportsItem']):
    """

    grants: Union["FileExportsGrantsType0", None]
    exports: list["FileExportsExportsItem"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.file_exports_exports_item import FileExportsExportsItem
        from ..models.file_exports_grants_type_0 import FileExportsGrantsType0

        grants: Union[None, dict[str, Any]]
        if isinstance(self.grants, FileExportsGrantsType0):
            grants = self.grants.to_dict()
        else:
            grants = self.grants

        exports = []
        for exports_item_data in self.exports:
            exports_item = exports_item_data.to_dict()
            exports.append(exports_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "grants": grants,
                "exports": exports,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.file_exports_exports_item import FileExportsExportsItem
        from ..models.file_exports_grants_type_0 import FileExportsGrantsType0

        d = dict(src_dict)

        def _parse_grants(data: object) -> Union["FileExportsGrantsType0", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                grants_type_0 = FileExportsGrantsType0.from_dict(data)

                return grants_type_0
            except:  # noqa: E722
                pass
            return cast(Union["FileExportsGrantsType0", None], data)

        grants = _parse_grants(d.pop("grants"))

        exports = []
        _exports = d.pop("exports")
        for exports_item_data in _exports:
            exports_item = FileExportsExportsItem.from_dict(exports_item_data)

            exports.append(exports_item)

        file_exports = cls(
            grants=grants,
            exports=exports,
        )

        file_exports.additional_properties = d
        return file_exports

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
