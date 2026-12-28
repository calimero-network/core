from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.app_components import AppComponents
from ..models.app_executor import AppExecutor
from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.grant_type_0 import GrantType0
    from ..models.grant_type_3 import GrantType3
    from ..models.app_restore import AppRestore
    from ..models.app_links import AppLinks
    from ..models.app_lineage import AppLineage
    from ..models.upgrade import Upgrade
    from ..models.grant_type_2 import GrantType2
    from ..models.grant_type_5 import GrantType5
    from ..models.package_ref import PackageRef
    from ..models.app_attached import AppAttached
    from ..models.grant_type_4 import GrantType4
    from ..models.grant_type_1 import GrantType1
    from ..models.restore_point import RestorePoint


T = TypeVar("T", bound="App")


@_attrs_define
class App:
    """An app instance as the directory records it. `initArgs` and the grants that name another person are its managers' to
    see: a member who does not manage its grants is answered neither (`grants` holds the others and their own).
    `executor` is absent for an SDK 0.12 app (wasmer), which this node lists but does not run; `release` is the package
    release it runs, absent for a record from before or a raw upload; `restore` is a restore from a backup under way;
    `restorePoint` the restore point of its last upgrade, which an owner or admin may undo for a week (`POST
    /apps/{app}/undo`); `egressEpoch` counts what ends the owner's bytes egress switch (a move, a release that does not
    declare it, an undo, a restore), absent at zero; `egressOff`: the instance's own egress switch is off (`POST
    /apps/{app}/egress`), absent while on; `lineage`: the package and signer a release declaring `lineage: pinned`
    pinned it to, and `floor`, the newest version it has been judged at, absent while unpinned: it moves only to
    releases of that package, never one older than `floor`; `embedSites`: the websites its owner or an admin named that
    may frame the pages its release marks (`PUT /apps/{app}/embed-sites`), absent while none.

        Attributes:
            app_id (str):
            name (str):
            group (int):
            bundle (str):
            owner (str):
            org (Union[None, str]):
            grants (list[Union['GrantType0', 'GrantType1', 'GrantType2', 'GrantType3', 'GrantType4', 'GrantType5']]):
            confirm_methods (list[str]):
            replicas (list[int]):
            created_at (int):
            metadata (Any): Free-form JSON: its shape is not this API's (see the description around it for whose it is).
            executor (Union[Unset, AppExecutor]):
            init_args (Union[Unset, Any]): Free-form JSON: its shape is not this API's (see the description around it for
                whose it is).
            compute_bundle (Union[Unset, str]):
            components (Union[Unset, AppComponents]):
            last_upgrade (Union[Unset, Upgrade]): The last upgrade tried on an app, done or failed: `from` and `to` are
                bundle hashes, `by` the account (or `operator`), `run` the organization-wide run it was part of, `apiKey` the
                upgrade key that made it. `class` and `reasons`: what the update classifier said of it, judged again where it
                applied (absent for a raw bundle and a failed upgrade); `approvedBy`: the first approver of a red update whose
                policy asks for a second. `auto`: it applied on its own under the app's update policy (`by` is `policy:auto-
                update`); `undo`: it undid the upgrade before it (`fromRelease` the release undone), with `useBackupSecrets`
                where the restore point's secret values were chosen. `afterUndo`: on an upgrade that failed after an undo, when
                that was and the release undone.
            owner_seen_at (Union[Unset, int]):
            deployment (Union[Unset, str]):
            release (Union[Unset, PackageRef]): One service of one package release: `service` is absent for a single-service
                bundle, `compute` (absent: false) marks the service's compute component.
            restore (Union[Unset, AppRestore]):
            links (Union[Unset, AppLinks]):
            attached (Union[Unset, AppAttached]):
            restore_point (Union[Unset, RestorePoint]): An app's one undo (`POST /apps/{app}/undo`): the release and bundle
                its last upgrade moved it from (`fromRelease`, `fromBundle`) and to, when (`at`, the start of the week to undo
                it) and by whom (`policy:auto-update` for an update that applied on its own), the run it was part of (a unit's
                members undo with their instance), the app group's snapshot (`file`: the node that holds it, absent where the
                upgrade ran nothing on the group) and `undoneAt` while an undo's restore is under way.
            egress_epoch (Union[Unset, int]):
            egress_off (Union[Unset, bool]):
            lineage (Union[Unset, AppLineage]):
            moving (Union[Unset, str]):
            replicas_epoch (Union[Unset, int]):
            secrets_as_of (Union[Unset, int]):
            embed_sites (Union[Unset, list[str]]):
    """

    app_id: str
    name: str
    group: int
    bundle: str
    owner: str
    org: Union[None, str]
    grants: list[
        Union[
            "GrantType0",
            "GrantType1",
            "GrantType2",
            "GrantType3",
            "GrantType4",
            "GrantType5",
        ]
    ]
    confirm_methods: list[str]
    replicas: list[int]
    created_at: int
    metadata: Any
    executor: Union[Unset, AppExecutor] = UNSET
    init_args: Union[Unset, Any] = UNSET
    compute_bundle: Union[Unset, str] = UNSET
    components: Union[Unset, AppComponents] = UNSET
    last_upgrade: Union[Unset, "Upgrade"] = UNSET
    owner_seen_at: Union[Unset, int] = UNSET
    deployment: Union[Unset, str] = UNSET
    release: Union[Unset, "PackageRef"] = UNSET
    restore: Union[Unset, "AppRestore"] = UNSET
    links: Union[Unset, "AppLinks"] = UNSET
    attached: Union[Unset, "AppAttached"] = UNSET
    restore_point: Union[Unset, "RestorePoint"] = UNSET
    egress_epoch: Union[Unset, int] = UNSET
    egress_off: Union[Unset, bool] = UNSET
    lineage: Union[Unset, "AppLineage"] = UNSET
    moving: Union[Unset, str] = UNSET
    replicas_epoch: Union[Unset, int] = UNSET
    secrets_as_of: Union[Unset, int] = UNSET
    embed_sites: Union[Unset, list[str]] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.grant_type_0 import GrantType0
        from ..models.grant_type_3 import GrantType3
        from ..models.app_restore import AppRestore
        from ..models.app_links import AppLinks
        from ..models.app_lineage import AppLineage
        from ..models.upgrade import Upgrade
        from ..models.grant_type_2 import GrantType2
        from ..models.grant_type_5 import GrantType5
        from ..models.package_ref import PackageRef
        from ..models.app_attached import AppAttached
        from ..models.grant_type_4 import GrantType4
        from ..models.grant_type_1 import GrantType1
        from ..models.restore_point import RestorePoint

        app_id = self.app_id

        name = self.name

        group = self.group

        bundle = self.bundle

        owner = self.owner

        org: Union[None, str]
        org = self.org

        grants = []
        for grants_item_data in self.grants:
            grants_item: dict[str, Any]
            if isinstance(grants_item_data, GrantType0):
                grants_item = grants_item_data.to_dict()
            elif isinstance(grants_item_data, GrantType1):
                grants_item = grants_item_data.to_dict()
            elif isinstance(grants_item_data, GrantType2):
                grants_item = grants_item_data.to_dict()
            elif isinstance(grants_item_data, GrantType3):
                grants_item = grants_item_data.to_dict()
            elif isinstance(grants_item_data, GrantType4):
                grants_item = grants_item_data.to_dict()
            else:
                grants_item = grants_item_data.to_dict()

            grants.append(grants_item)

        confirm_methods = self.confirm_methods

        replicas = self.replicas

        created_at = self.created_at

        metadata = self.metadata

        executor: Union[Unset, str] = UNSET
        if not isinstance(self.executor, Unset):
            executor = self.executor.value

        init_args = self.init_args

        compute_bundle = self.compute_bundle

        components: Union[Unset, str] = UNSET
        if not isinstance(self.components, Unset):
            components = self.components.value

        last_upgrade: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.last_upgrade, Unset):
            last_upgrade = self.last_upgrade.to_dict()

        owner_seen_at = self.owner_seen_at

        deployment = self.deployment

        release: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.release, Unset):
            release = self.release.to_dict()

        restore: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.restore, Unset):
            restore = self.restore.to_dict()

        links: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.links, Unset):
            links = self.links.to_dict()

        attached: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.attached, Unset):
            attached = self.attached.to_dict()

        restore_point: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.restore_point, Unset):
            restore_point = self.restore_point.to_dict()

        egress_epoch = self.egress_epoch

        egress_off = self.egress_off

        lineage: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.lineage, Unset):
            lineage = self.lineage.to_dict()

        moving = self.moving

        replicas_epoch = self.replicas_epoch

        secrets_as_of = self.secrets_as_of

        embed_sites: Union[Unset, list[str]] = UNSET
        if not isinstance(self.embed_sites, Unset):
            embed_sites = self.embed_sites

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "appId": app_id,
                "name": name,
                "group": group,
                "bundle": bundle,
                "owner": owner,
                "org": org,
                "grants": grants,
                "confirmMethods": confirm_methods,
                "replicas": replicas,
                "createdAt": created_at,
                "metadata": metadata,
            }
        )
        if executor is not UNSET:
            field_dict["executor"] = executor
        if init_args is not UNSET:
            field_dict["initArgs"] = init_args
        if compute_bundle is not UNSET:
            field_dict["computeBundle"] = compute_bundle
        if components is not UNSET:
            field_dict["components"] = components
        if last_upgrade is not UNSET:
            field_dict["lastUpgrade"] = last_upgrade
        if owner_seen_at is not UNSET:
            field_dict["ownerSeenAt"] = owner_seen_at
        if deployment is not UNSET:
            field_dict["deployment"] = deployment
        if release is not UNSET:
            field_dict["release"] = release
        if restore is not UNSET:
            field_dict["restore"] = restore
        if links is not UNSET:
            field_dict["links"] = links
        if attached is not UNSET:
            field_dict["attached"] = attached
        if restore_point is not UNSET:
            field_dict["restorePoint"] = restore_point
        if egress_epoch is not UNSET:
            field_dict["egressEpoch"] = egress_epoch
        if egress_off is not UNSET:
            field_dict["egressOff"] = egress_off
        if lineage is not UNSET:
            field_dict["lineage"] = lineage
        if moving is not UNSET:
            field_dict["moving"] = moving
        if replicas_epoch is not UNSET:
            field_dict["replicasEpoch"] = replicas_epoch
        if secrets_as_of is not UNSET:
            field_dict["secretsAsOf"] = secrets_as_of
        if embed_sites is not UNSET:
            field_dict["embedSites"] = embed_sites

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.grant_type_0 import GrantType0
        from ..models.grant_type_3 import GrantType3
        from ..models.app_restore import AppRestore
        from ..models.app_links import AppLinks
        from ..models.app_lineage import AppLineage
        from ..models.upgrade import Upgrade
        from ..models.grant_type_2 import GrantType2
        from ..models.grant_type_5 import GrantType5
        from ..models.package_ref import PackageRef
        from ..models.app_attached import AppAttached
        from ..models.grant_type_4 import GrantType4
        from ..models.grant_type_1 import GrantType1
        from ..models.restore_point import RestorePoint

        d = dict(src_dict)
        app_id = d.pop("appId")

        name = d.pop("name")

        group = d.pop("group")

        bundle = d.pop("bundle")

        owner = d.pop("owner")

        def _parse_org(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        org = _parse_org(d.pop("org"))

        grants = []
        _grants = d.pop("grants")
        for grants_item_data in _grants:

            def _parse_grants_item(
                data: object,
            ) -> Union[
                "GrantType0",
                "GrantType1",
                "GrantType2",
                "GrantType3",
                "GrantType4",
                "GrantType5",
            ]:
                try:
                    if not isinstance(data, dict):
                        raise TypeError()
                    componentsschemas_grant_type_0 = GrantType0.from_dict(data)

                    return componentsschemas_grant_type_0
                except:  # noqa: E722
                    pass
                try:
                    if not isinstance(data, dict):
                        raise TypeError()
                    componentsschemas_grant_type_1 = GrantType1.from_dict(data)

                    return componentsschemas_grant_type_1
                except:  # noqa: E722
                    pass
                try:
                    if not isinstance(data, dict):
                        raise TypeError()
                    componentsschemas_grant_type_2 = GrantType2.from_dict(data)

                    return componentsschemas_grant_type_2
                except:  # noqa: E722
                    pass
                try:
                    if not isinstance(data, dict):
                        raise TypeError()
                    componentsschemas_grant_type_3 = GrantType3.from_dict(data)

                    return componentsschemas_grant_type_3
                except:  # noqa: E722
                    pass
                try:
                    if not isinstance(data, dict):
                        raise TypeError()
                    componentsschemas_grant_type_4 = GrantType4.from_dict(data)

                    return componentsschemas_grant_type_4
                except:  # noqa: E722
                    pass
                if not isinstance(data, dict):
                    raise TypeError()
                componentsschemas_grant_type_5 = GrantType5.from_dict(data)

                return componentsschemas_grant_type_5

            grants_item = _parse_grants_item(grants_item_data)

            grants.append(grants_item)

        confirm_methods = cast(list[str], d.pop("confirmMethods"))

        replicas = cast(list[int], d.pop("replicas"))

        created_at = d.pop("createdAt")

        metadata = d.pop("metadata")

        _executor = d.pop("executor", UNSET)
        executor: Union[Unset, AppExecutor]
        if isinstance(_executor, Unset):
            executor = UNSET
        else:
            executor = AppExecutor(_executor)

        init_args = d.pop("initArgs", UNSET)

        compute_bundle = d.pop("computeBundle", UNSET)

        _components = d.pop("components", UNSET)
        components: Union[Unset, AppComponents]
        if isinstance(_components, Unset):
            components = UNSET
        else:
            components = AppComponents(_components)

        _last_upgrade = d.pop("lastUpgrade", UNSET)
        last_upgrade: Union[Unset, Upgrade]
        if isinstance(_last_upgrade, Unset):
            last_upgrade = UNSET
        else:
            last_upgrade = Upgrade.from_dict(_last_upgrade)

        owner_seen_at = d.pop("ownerSeenAt", UNSET)

        deployment = d.pop("deployment", UNSET)

        _release = d.pop("release", UNSET)
        release: Union[Unset, PackageRef]
        if isinstance(_release, Unset):
            release = UNSET
        else:
            release = PackageRef.from_dict(_release)

        _restore = d.pop("restore", UNSET)
        restore: Union[Unset, AppRestore]
        if isinstance(_restore, Unset):
            restore = UNSET
        else:
            restore = AppRestore.from_dict(_restore)

        _links = d.pop("links", UNSET)
        links: Union[Unset, AppLinks]
        if isinstance(_links, Unset):
            links = UNSET
        else:
            links = AppLinks.from_dict(_links)

        _attached = d.pop("attached", UNSET)
        attached: Union[Unset, AppAttached]
        if isinstance(_attached, Unset):
            attached = UNSET
        else:
            attached = AppAttached.from_dict(_attached)

        _restore_point = d.pop("restorePoint", UNSET)
        restore_point: Union[Unset, RestorePoint]
        if isinstance(_restore_point, Unset):
            restore_point = UNSET
        else:
            restore_point = RestorePoint.from_dict(_restore_point)

        egress_epoch = d.pop("egressEpoch", UNSET)

        egress_off = d.pop("egressOff", UNSET)

        _lineage = d.pop("lineage", UNSET)
        lineage: Union[Unset, AppLineage]
        if isinstance(_lineage, Unset):
            lineage = UNSET
        else:
            lineage = AppLineage.from_dict(_lineage)

        moving = d.pop("moving", UNSET)

        replicas_epoch = d.pop("replicasEpoch", UNSET)

        secrets_as_of = d.pop("secretsAsOf", UNSET)

        embed_sites = cast(list[str], d.pop("embedSites", UNSET))

        app = cls(
            app_id=app_id,
            name=name,
            group=group,
            bundle=bundle,
            owner=owner,
            org=org,
            grants=grants,
            confirm_methods=confirm_methods,
            replicas=replicas,
            created_at=created_at,
            metadata=metadata,
            executor=executor,
            init_args=init_args,
            compute_bundle=compute_bundle,
            components=components,
            last_upgrade=last_upgrade,
            owner_seen_at=owner_seen_at,
            deployment=deployment,
            release=release,
            restore=restore,
            links=links,
            attached=attached,
            restore_point=restore_point,
            egress_epoch=egress_epoch,
            egress_off=egress_off,
            lineage=lineage,
            moving=moving,
            replicas_epoch=replicas_epoch,
            secrets_as_of=secrets_as_of,
            embed_sites=embed_sites,
        )

        app.additional_properties = d
        return app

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
