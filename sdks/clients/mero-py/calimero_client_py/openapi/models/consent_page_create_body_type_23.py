from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.consent_page_create_body_type_23_kind import (
    ConsentPageCreateBodyType23Kind,
)
from ..types import UNSET, Unset
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.consent_page_create_body_type_23_subject import (
        ConsentPageCreateBodyType23Subject,
    )


T = TypeVar("T", bound="ConsentPageCreateBodyType23")


@_attrs_define
class ConsentPageCreateBodyType23:
    """
    Attributes:
        kind (ConsentPageCreateBodyType23Kind):
        return_to (str):
        subject (Union[Unset, ConsentPageCreateBodyType23Subject]):
    """

    kind: ConsentPageCreateBodyType23Kind
    return_to: str
    subject: Union[Unset, "ConsentPageCreateBodyType23Subject"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.consent_page_create_body_type_23_subject import (
            ConsentPageCreateBodyType23Subject,
        )

        kind = self.kind.value

        return_to = self.return_to

        subject: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.subject, Unset):
            subject = self.subject.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "kind": kind,
                "returnTo": return_to,
            }
        )
        if subject is not UNSET:
            field_dict["subject"] = subject

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.consent_page_create_body_type_23_subject import (
            ConsentPageCreateBodyType23Subject,
        )

        d = dict(src_dict)
        kind = ConsentPageCreateBodyType23Kind(d.pop("kind"))

        return_to = d.pop("returnTo")

        _subject = d.pop("subject", UNSET)
        subject: Union[Unset, ConsentPageCreateBodyType23Subject]
        if isinstance(_subject, Unset):
            subject = UNSET
        else:
            subject = ConsentPageCreateBodyType23Subject.from_dict(_subject)

        consent_page_create_body_type_23 = cls(
            kind=kind,
            return_to=return_to,
            subject=subject,
        )

        return consent_page_create_body_type_23
