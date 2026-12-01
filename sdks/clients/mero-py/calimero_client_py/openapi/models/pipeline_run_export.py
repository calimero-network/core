from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.file_export import FileExport


T = TypeVar("T", bound="PipelineRunExport")


@_attrs_define
class PipelineRunExport:
    """What `POST /apps/{app}/pipeline-runs/{run}/export` answers: the files of the run's final steps, each as a file
    export answers it, and the ids of those the app no longer holds (`missing`).

        Attributes:
            files (list['FileExport']):
            missing (Union[Unset, list[str]]):
    """

    files: list["FileExport"]
    missing: Union[Unset, list[str]] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.file_export import FileExport

        files = []
        for files_item_data in self.files:
            files_item = files_item_data.to_dict()
            files.append(files_item)

        missing: Union[Unset, list[str]] = UNSET
        if not isinstance(self.missing, Unset):
            missing = self.missing

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "files": files,
            }
        )
        if missing is not UNSET:
            field_dict["missing"] = missing

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.file_export import FileExport

        d = dict(src_dict)
        files = []
        _files = d.pop("files")
        for files_item_data in _files:
            files_item = FileExport.from_dict(files_item_data)

            files.append(files_item)

        missing = cast(list[str], d.pop("missing", UNSET))

        pipeline_run_export = cls(
            files=files,
            missing=missing,
        )

        pipeline_run_export.additional_properties = d
        return pipeline_run_export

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
