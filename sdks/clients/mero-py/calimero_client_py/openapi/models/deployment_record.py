from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.deployer_type_1 import DeployerType1
    from ..models.deployer_type_0 import DeployerType0
    from ..models.deployment_record_transfer import DeploymentRecordTransfer
    from ..models.deployment_record_apps import DeploymentRecordApps
    from ..models.deployment_record_transferred import DeploymentRecordTransferred
    from ..models.deployment_sign_up import DeploymentSignUp


T = TypeVar("T", bound="DeploymentRecord")


@_attrs_define
class DeploymentRecord:
    """A deployment as the directory records it: the release it offers by app name (`addedAt` Unix seconds), who created it
    and when (Unix seconds), and its sign-up setting once its managers set one (`signUp`).

        Attributes:
            id (str):
            name (str):
            owner (Union['DeployerType0', 'DeployerType1']): An account or an organization.
            apps (DeploymentRecordApps):
            created_by (str):
            created_at (int):
            transfer (Union[Unset, DeploymentRecordTransfer]):
            transferred (Union[Unset, DeploymentRecordTransferred]):
            sign_up (Union[Unset, DeploymentSignUp]): A deployment's sign-up setting: its policy, the accounts a minute it
                takes on each node (`perMinute`, the log admits that many times the cluster's replica nodes in a minute) and the
                accounts it takes in all (`total`). A deployment that never set one has none: under the cluster's `deployments`
                policy it takes no sign-ups (a deployment opts in), under any other the cluster's policy alone judges sign-ups
                through it.
    """

    id: str
    name: str
    owner: Union["DeployerType0", "DeployerType1"]
    apps: "DeploymentRecordApps"
    created_by: str
    created_at: int
    transfer: Union[Unset, "DeploymentRecordTransfer"] = UNSET
    transferred: Union[Unset, "DeploymentRecordTransferred"] = UNSET
    sign_up: Union[Unset, "DeploymentSignUp"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.deployer_type_1 import DeployerType1
        from ..models.deployer_type_0 import DeployerType0
        from ..models.deployment_record_transfer import DeploymentRecordTransfer
        from ..models.deployment_record_apps import DeploymentRecordApps
        from ..models.deployment_record_transferred import DeploymentRecordTransferred
        from ..models.deployment_sign_up import DeploymentSignUp

        id = self.id

        name = self.name

        owner: dict[str, Any]
        if isinstance(self.owner, DeployerType0):
            owner = self.owner.to_dict()
        else:
            owner = self.owner.to_dict()

        apps = self.apps.to_dict()

        created_by = self.created_by

        created_at = self.created_at

        transfer: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.transfer, Unset):
            transfer = self.transfer.to_dict()

        transferred: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.transferred, Unset):
            transferred = self.transferred.to_dict()

        sign_up: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.sign_up, Unset):
            sign_up = self.sign_up.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "name": name,
                "owner": owner,
                "apps": apps,
                "createdBy": created_by,
                "createdAt": created_at,
            }
        )
        if transfer is not UNSET:
            field_dict["transfer"] = transfer
        if transferred is not UNSET:
            field_dict["transferred"] = transferred
        if sign_up is not UNSET:
            field_dict["signUp"] = sign_up

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.deployer_type_1 import DeployerType1
        from ..models.deployer_type_0 import DeployerType0
        from ..models.deployment_record_transfer import DeploymentRecordTransfer
        from ..models.deployment_record_apps import DeploymentRecordApps
        from ..models.deployment_record_transferred import DeploymentRecordTransferred
        from ..models.deployment_sign_up import DeploymentSignUp

        d = dict(src_dict)
        id = d.pop("id")

        name = d.pop("name")

        def _parse_owner(data: object) -> Union["DeployerType0", "DeployerType1"]:
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                componentsschemas_deployer_type_0 = DeployerType0.from_dict(data)

                return componentsschemas_deployer_type_0
            except:  # noqa: E722
                pass
            if not isinstance(data, dict):
                raise TypeError()
            componentsschemas_deployer_type_1 = DeployerType1.from_dict(data)

            return componentsschemas_deployer_type_1

        owner = _parse_owner(d.pop("owner"))

        apps = DeploymentRecordApps.from_dict(d.pop("apps"))

        created_by = d.pop("createdBy")

        created_at = d.pop("createdAt")

        _transfer = d.pop("transfer", UNSET)
        transfer: Union[Unset, DeploymentRecordTransfer]
        if isinstance(_transfer, Unset):
            transfer = UNSET
        else:
            transfer = DeploymentRecordTransfer.from_dict(_transfer)

        _transferred = d.pop("transferred", UNSET)
        transferred: Union[Unset, DeploymentRecordTransferred]
        if isinstance(_transferred, Unset):
            transferred = UNSET
        else:
            transferred = DeploymentRecordTransferred.from_dict(_transferred)

        _sign_up = d.pop("signUp", UNSET)
        sign_up: Union[Unset, DeploymentSignUp]
        if isinstance(_sign_up, Unset):
            sign_up = UNSET
        else:
            sign_up = DeploymentSignUp.from_dict(_sign_up)

        deployment_record = cls(
            id=id,
            name=name,
            owner=owner,
            apps=apps,
            created_by=created_by,
            created_at=created_at,
            transfer=transfer,
            transferred=transferred,
            sign_up=sign_up,
        )

        deployment_record.additional_properties = d
        return deployment_record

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
