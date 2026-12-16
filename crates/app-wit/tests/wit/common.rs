//! The parsed WIT package, and the questions the tests ask of it.

use std::collections::BTreeSet;

use calimero_app_wit::{VERSION, WIT_DIR};
use wit_parser::{
    Function, InterfaceId, PackageId, Resolve, Type, TypeDefKind, TypeId, World, WorldItem,
};

/// `crates/app-wit/wit/` parsed, with the `calimero:app` package it holds.
pub struct Wit {
    resolve: Resolve,
    package: PackageId,
}

impl Wit {
    pub fn load() -> Self {
        let mut resolve = Resolve::default();
        let (package, _) = resolve.push_dir(WIT_DIR).expect("the wit directory parses");
        Self { resolve, package }
    }

    /// The world `name` of the package (`app` or `compute`).
    pub fn world(&self, name: &str) -> &World {
        let id = self
            .resolve
            .select_world(&[self.package], Some(name))
            .unwrap_or_else(|e| panic!("world {name}: {e}"));
        &self.resolve.worlds[id]
    }

    /// The fully qualified interfaces the world imports, as the allow-lists spell them.
    ///
    /// A world's `use types.{..}` surfaces as imported types, which are no interface and are
    /// skipped; any other kind of import fails the test.
    pub fn imports(&self, world: &str) -> BTreeSet<String> {
        self.world(world)
            .imports
            .values()
            .filter_map(|item| match item {
                WorldItem::Interface { id, .. } => Some(self.qualified(*id)),
                WorldItem::Type { .. } => None,
                other => panic!("world {world} imports a non-interface: {other:?}"),
            })
            .collect()
    }

    /// The name of the world's one export, which must be a function.
    pub fn only_export(&self, world: &str) -> &str {
        let exports: Vec<_> = self.world(world).exports.values().collect();
        match exports.as_slice() {
            [WorldItem::Function(f)] => &f.name,
            other => panic!("world {world} must export one function, exports {other:?}"),
        }
    }

    /// Whether the package's `interface` declares `function`.
    pub fn declares(&self, interface: &str, function: &str) -> bool {
        self.interface_functions(interface).contains_key(function)
    }

    /// The error type of `function` of `interface`, which must answer a `result<_, E>`, with
    /// `use` aliases followed to the type they name.
    pub fn error_type(&self, interface: &str, function: &str) -> TypeId {
        let f = &self.interface_functions(interface)[function];
        let Some(Type::Id(id)) = f.result else {
            panic!("{interface}.{function} answers no result");
        };
        match &self.resolve.types[self.resolved(id)].kind {
            TypeDefKind::Result(r) if r.ok.is_none() => match r.err {
                Some(Type::Id(err)) => self.resolved(err),
                _ => panic!("{interface}.{function} has no named error type"),
            },
            other => panic!("{interface}.{function} answers {other:?}, not result<_, E>"),
        }
    }

    fn resolved(&self, mut id: TypeId) -> TypeId {
        while let TypeDefKind::Type(Type::Id(next)) = self.resolve.types[id].kind {
            id = next;
        }
        id
    }

    fn interface_functions(&self, interface: &str) -> &wit_parser::IndexMap<String, Function> {
        let id = self.resolve.packages[self.package]
            .interfaces
            .get(interface)
            .unwrap_or_else(|| panic!("interface {interface} is declared"));
        &self.resolve.interfaces[*id].functions
    }

    /// Every interface of the vendored package `namespace:name` (`wasi:sockets`), qualified.
    pub fn package_interfaces(&self, namespace: &str, name: &str) -> BTreeSet<String> {
        let (_, package) = self
            .resolve
            .packages
            .iter()
            .find(|(_, p)| p.name.namespace == namespace && p.name.name == name)
            .unwrap_or_else(|| panic!("no package {namespace}:{name} in the wit directory"));
        package
            .interfaces
            .values()
            .map(|id| self.qualified(*id))
            .collect()
    }

    /// `namespace:package/interface@version`, the spelling of the allow-lists.
    fn qualified(&self, id: InterfaceId) -> String {
        let interface = &self.resolve.interfaces[id];
        let package = &self.resolve.packages[interface.package.expect("interface has a package")];
        let name = &package.name;
        let version = name
            .version
            .as_ref()
            .map(|v| format!("@{v}"))
            .unwrap_or_default();
        let interface = interface
            .name
            .as_deref()
            .expect("imported interfaces are named");
        format!("{}:{}/{interface}{version}", name.namespace, name.name)
    }
}

/// `calimero:app/<interface>@<VERSION>`.
pub fn app_interface(interface: &str) -> String {
    format!("calimero:app/{interface}@{VERSION}")
}

/// An allow-list as a set, to compare with [`Wit::imports`].
pub fn set(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}
