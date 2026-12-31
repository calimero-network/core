from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.operator_proof import OperatorProof
    from ..models.secret_limits import SecretLimits


T = TypeVar("T", bound="OpsSecretSetBody")


@_attrs_define
class OpsSecretSetBody:
    """
    Attributes:
        value (str):
        packages (list[str]):
        signers (list[str]):
        hosts (list[str]):
        limits (Union[Unset, SecretLimits]): The operator's monthly ceiling on one of its secrets, per grantee (each
            instance and each organization it grants) in `total` over every grantee and instance it reached, whatever grant
            reached it, and in `perOrg` for each organization whose instances it reached, whatever grant reached them, reset
            when the UTC month turns: `requests`, the requests the node sent carrying it; `units`, by pattern (a unit's
            name, or a prefix ending in `*`; at most 16), what the runs that carried it reported with `env::usage`. Unit
            limits need a request limit beside them, per grantee, in `total` and in `perOrg`: units are the app's word,
            requests the node's count. Reached, a request that would carry the secret is refused `SecretLimitReached` and
            the secret is not attached.
        version (Union[Unset, int]):
        operator_proof (Union[Unset, OperatorProof]): The operator key's Ed25519 signature (hex) over the statement a
            `428 OPERATOR_SIGNATURE_REQUIRED` named, with that statement's nonce, or better one of the signer's own in the
            same form, whose expiry its own clock names.
    """

    value: str
    packages: list[str]
    signers: list[str]
    hosts: list[str]
    limits: Union[Unset, "SecretLimits"] = UNSET
    version: Union[Unset, int] = UNSET
    operator_proof: Union[Unset, "OperatorProof"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_proof import OperatorProof
        from ..models.secret_limits import SecretLimits

        value = self.value

        packages = self.packages

        signers = self.signers

        hosts = self.hosts

        limits: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.limits, Unset):
            limits = self.limits.to_dict()

        version = self.version

        operator_proof: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.operator_proof, Unset):
            operator_proof = self.operator_proof.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "value": value,
                "packages": packages,
                "signers": signers,
                "hosts": hosts,
            }
        )
        if limits is not UNSET:
            field_dict["limits"] = limits
        if version is not UNSET:
            field_dict["version"] = version
        if operator_proof is not UNSET:
            field_dict["operatorProof"] = operator_proof

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_proof import OperatorProof
        from ..models.secret_limits import SecretLimits

        d = dict(src_dict)
        value = d.pop("value")

        packages = cast(list[str], d.pop("packages"))

        signers = cast(list[str], d.pop("signers"))

        hosts = cast(list[str], d.pop("hosts"))

        _limits = d.pop("limits", UNSET)
        limits: Union[Unset, SecretLimits]
        if isinstance(_limits, Unset):
            limits = UNSET
        else:
            limits = SecretLimits.from_dict(_limits)

        version = d.pop("version", UNSET)

        _operator_proof = d.pop("operatorProof", UNSET)
        operator_proof: Union[Unset, OperatorProof]
        if isinstance(_operator_proof, Unset):
            operator_proof = UNSET
        else:
            operator_proof = OperatorProof.from_dict(_operator_proof)

        ops_secret_set_body = cls(
            value=value,
            packages=packages,
            signers=signers,
            hosts=hosts,
            limits=limits,
            version=version,
            operator_proof=operator_proof,
        )

        return ops_secret_set_body
