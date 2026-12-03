//! The `types` section: each app type the old ABI's callers exchange, compared by name and
//! then by structure.
//!
//! A type's direction follows from where the old ABI uses it, through every type its shape
//! names: a parameter of a method called from outside is **sent** (the app reads it, so the new
//! shape must accept every old value), a result, error or event is **read** (clients decode it,
//! so the new shape must stay within the old one), and a type used both ways must keep both.
//!
//! - **Fields**: a sent record may gain a field callers may leave out (`option<..>` or
//!   `optional`), not a required one, and may not drop one; a read record may gain any field
//!   (every generated client ignores keys it does not know: TypeScript and Python read plain
//!   objects, Swift's `Decodable` skips them and the Kotlin client's `Json` has
//!   `ignoreUnknownKeys = true`), and may drop only one that was already `optional`.
//! - **Variants**: a sent enum may gain a variant, not lose one; a read enum may lose a variant,
//!   not gain one, since a client that decodes it exhaustively (a Swift or Kotlin enum, a
//!   `switch` over a TypeScript union) has no case for it.
//! - **Retyped** fields, payloads and items follow [`widens`]: wider when sent, narrower when
//!   read. A changed shape kind, tagging style, tuple length or generic parameter count breaks.
//! - **Known and unknown**: a type gaining a shape is compatible (clients typed it as any
//!   JSON); losing one breaks, since regenerated clients lose its type and the diff can no
//!   longer check it.
//!
//! Each type is compared once, by its entry name, so a recursive type (`Tree` holding
//! `list<Tree>`) or a generic one (`Page<T>`, reached as `Page<Item>`) is walked once per
//! direction: a generic type's own fields are compared with its parameters as they are named.

use std::collections::BTreeMap;

use super::{called_from_outside, widens, Diff, Severity};
use crate::abi::{AppAbi, EnumRepr, Field, Shape, TypeDef, Variant, VariantData};
use crate::ty::Type;

/// How the old ABI's callers exchange a type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Use {
    /// Callers send it: a method parameter, or inside one.
    sent: bool,
    /// Callers read it: a result, error or event, or inside one.
    read: bool,
}

const SENT: Use = Use {
    sent: true,
    read: false,
};
const READ: Use = Use {
    sent: false,
    read: true,
};

impl Use {
    const fn covers(self, other: Self) -> bool {
        (self.sent || !other.sent) && (self.read || !other.read)
    }

    const fn with(self, other: Self) -> Self {
        Self {
            sent: self.sent || other.sent,
            read: self.read || other.read,
        }
    }
}

/// Each app type the old ABI's callers send or read, by entry name, through the shapes either
/// ABI gives it.
fn uses(old: &AppAbi, new: &AppAbi) -> BTreeMap<String, Use> {
    let mut work: Vec<(Type, Use)> = Vec::new();
    for m in old.methods.values().filter(|m| called_from_outside(m)) {
        work.extend(m.params.iter().map(|(_, t)| (t.clone(), SENT)));
        work.push((m.returns.clone(), READ));
    }
    for fields in old.errors.values().chain(old.events.values()) {
        work.extend(fields.values().map(|t| (t.clone(), READ)));
    }
    let mut out: BTreeMap<String, Use> = BTreeMap::new();
    while let Some((ty, u)) = work.pop() {
        let mut named = Vec::new();
        nested_named(&ty, &mut named);
        for t in named {
            let Some((name, args)) = t.named_parts() else {
                continue;
            };
            work.extend(args.into_iter().map(|a| (a, u)));
            let seen = out.entry(name.clone()).or_default();
            if seen.covers(u) {
                continue;
            }
            *seen = seen.with(u);
            for def in [old.types.get(&name), new.types.get(&name)]
                .into_iter()
                .flatten()
            {
                // The parameters are the arguments' business, pushed above.
                let blank = vec![Type::Unit; def.params.len()];
                work.extend(
                    def.shape
                        .types()
                        .into_iter()
                        .map(|t| (t.substitute(&def.params, &blank), u)),
                );
            }
        }
    }
    out
}

/// Every [`Type::Named`] inside `ty`, itself included.
fn nested_named<'t>(ty: &'t Type, out: &mut Vec<&'t Type>) {
    match ty {
        Type::Named(_) => out.push(ty),
        Type::Option(t) | Type::List(t) | Type::Set(t) | Type::Array(t, _) => {
            nested_named(t, out);
        }
        Type::Map(k, v) => {
            nested_named(k, out);
            nested_named(v, out);
        }
        Type::Tuple(ts) => ts.iter().for_each(|t| nested_named(t, out)),
        _ => {}
    }
}

fn repr_text(repr: &EnumRepr) -> String {
    match repr {
        EnumRepr::External => "external".to_owned(),
        EnumRepr::Internal { tag } => format!("internal (tag `{tag}`)"),
        EnumRepr::Adjacent { tag, content } => {
            format!("adjacent (tag `{tag}`, content `{content}`)")
        }
        EnumRepr::Untagged => "untagged".to_owned(),
    }
}

fn params_text(params: &[String]) -> String {
    if params.is_empty() {
        "none".to_owned()
    } else {
        format!("<{}>", params.join(", "))
    }
}

/// Whether a caller may leave the field out of what it sends: serde reads a missing `Option`
/// as `None`, and an `optional` field is one the app's own type writes without, so reads back
/// without.
const fn may_omit(f: &Field) -> bool {
    f.optional || f.ty.is_optional()
}

impl Diff {
    /// Changes inside the shapes of the types the old ABI's callers exchange.
    pub(super) fn types(&mut self, old: &AppAbi, new: &AppAbi) {
        for (name, u) in uses(old, new) {
            let mut c = Compare {
                d: self,
                subject: format!("type {name}"),
                u,
            };
            match (old.types.get(&name), new.types.get(&name)) {
                (None, None) => {}
                (None, Some(_)) => c.push(
                    Severity::Compatible,
                    "shape now described (clients typed it as any JSON)",
                ),
                (Some(_), None) => c.push(
                    Severity::Breaking,
                    "shape no longer described: clients generated from the new ABI lose its type, and its changes go unchecked",
                ),
                (Some(o), Some(n)) => c.def(o, n),
            }
        }
    }
}

/// One type's comparison.
struct Compare<'d> {
    d: &'d mut Diff,
    subject: String,
    u: Use,
}

impl Compare<'_> {
    fn push(&mut self, severity: Severity, message: impl Into<String>) {
        self.d.push(severity, self.subject.clone(), message);
    }

    /// A change that holds for senders when `send_ok` and for readers when `read_ok`; the
    /// reason names the side it breaks.
    fn change(&mut self, what: String, send_ok: bool, read_ok: bool, why: (&str, &str)) {
        let (severity, message) = if self.u.sent && !send_ok {
            (Severity::Breaking, format!("{what}: {}", why.0))
        } else if self.u.read && !read_ok {
            (Severity::Breaking, format!("{what}: {}", why.1))
        } else {
            (Severity::Compatible, what)
        };
        self.push(severity, message);
    }

    fn def(&mut self, o: &TypeDef, n: &TypeDef) {
        if o.params.len() != n.params.len() {
            self.push(
                Severity::Breaking,
                format!(
                    "generic parameters {} -> {}",
                    params_text(&o.params),
                    params_text(&n.params)
                ),
            );
            return;
        }
        let renamed = o.params != n.params;
        if renamed {
            self.push(
                Severity::Compatible,
                format!(
                    "generic parameters renamed {} -> {}",
                    params_text(&o.params),
                    params_text(&n.params)
                ),
            );
        }
        let old_names: Vec<Type> = o.params.iter().cloned().map(Type::Named).collect();
        let n_shape = if renamed {
            n.instantiate(&old_names)
        } else {
            n.shape.clone()
        };
        self.shape(&o.shape, &n_shape);
    }

    fn shape(&mut self, o: &Shape, n: &Shape) {
        match (o, n) {
            (Shape::Record(of), Shape::Record(nf)) => self.fields("", of, nf),
            (Shape::Newtype(ot), Shape::Newtype(nt)) => self.ty("inner type", ot, nt),
            (Shape::Tuple(ot), Shape::Tuple(nt)) => self.items("", ot, nt),
            (Shape::Unit, Shape::Unit) => {}
            (
                Shape::Enum {
                    repr: orepr,
                    variants: ov,
                },
                Shape::Enum {
                    repr: nrepr,
                    variants: nv,
                },
            ) => {
                if orepr != nrepr {
                    self.push(
                        Severity::Breaking,
                        format!(
                            "tagging {} -> {}: the JSON of every variant changes",
                            repr_text(orepr),
                            repr_text(nrepr)
                        ),
                    );
                }
                self.variants(nrepr, ov, nv);
            }
            _ => self.push(
                Severity::Breaking,
                format!("shape {} -> {}", o.kind(), n.kind()),
            ),
        }
    }

    /// `what` changed from `o` to `n`: senders need it to widen, readers to narrow.
    fn ty(&mut self, what: &str, o: &Type, n: &Type) {
        if o == n {
            return;
        }
        let (wider, narrower) = (widens(o, n), widens(n, o));
        let how = match (wider, narrower) {
            (true, false) => "widened",
            (false, true) => "narrowed",
            _ => "changed",
        };
        self.change(
            format!("{what} {how}: {o} -> {n}"),
            wider,
            narrower,
            (
                "values callers send in the old type are refused",
                "clients get values outside the old type",
            ),
        );
    }

    fn items(&mut self, at: &str, o: &[Type], n: &[Type]) {
        if o.len() != n.len() {
            self.push(
                Severity::Breaking,
                format!("{at}{} items -> {}", o.len(), n.len()),
            );
            return;
        }
        for (i, (ot, nt)) in o.iter().zip(n).enumerate() {
            self.ty(&format!("{at}item {i}"), ot, nt);
        }
    }

    fn fields(&mut self, at: &str, o: &[Field], n: &[Field]) {
        let old: BTreeMap<&str, &Field> = o.iter().map(|f| (f.name.as_str(), f)).collect();
        let new: BTreeMap<&str, &Field> = n.iter().map(|f| (f.name.as_str(), f)).collect();
        for (name, of) in &old {
            let Some(nf) = new.get(name) else {
                self.change(
                    format!("{at}field `{name}` removed"),
                    false,
                    of.optional,
                    (
                        "callers that send it are no longer heard",
                        "clients that read it break",
                    ),
                );
                continue;
            };
            if of.optional != nf.optional {
                let what = if nf.optional {
                    format!("{at}field `{name}` may now be left out")
                } else {
                    format!("{at}field `{name}` is now always written")
                };
                self.change(
                    what,
                    !may_omit(of) || may_omit(nf),
                    of.optional || !nf.optional,
                    (
                        "callers that leave it out fail",
                        "clients that expect it break",
                    ),
                );
            }
            self.ty(&format!("{at}field `{name}`"), &of.ty, &nf.ty);
        }
        for (name, nf) in &new {
            if old.contains_key(name) {
                continue;
            }
            let required = if may_omit(nf) { "optional" } else { "required" };
            self.change(
                format!("{at}{required} field `{name}` added ({})", nf.ty),
                may_omit(nf),
                true,
                ("callers that leave it out fail", ""),
            );
        }
        let order = |fs: &[Field]| fs.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        if old.keys().eq(new.keys()) && order(o) != order(n) {
            self.push(
                Severity::Compatible,
                format!("{at}fields reordered (JSON names them)"),
            );
        }
    }

    fn variants(&mut self, repr: &EnumRepr, o: &[Variant], n: &[Variant]) {
        let old: BTreeMap<&str, &Variant> = o.iter().map(|v| (v.name.as_str(), v)).collect();
        let new: BTreeMap<&str, &Variant> = n.iter().map(|v| (v.name.as_str(), v)).collect();
        for (name, ov) in &old {
            let Some(nv) = new.get(name) else {
                self.change(
                    format!("variant `{name}` removed"),
                    false,
                    true,
                    ("callers that send it are refused", ""),
                );
                continue;
            };
            let at = format!("variant `{name}` ");
            match (&ov.data, &nv.data) {
                (VariantData::Unit, VariantData::Unit) => {}
                (VariantData::Newtype(ot), VariantData::Newtype(nt)) => {
                    self.ty(&format!("{at}payload"), ot, nt);
                }
                (VariantData::Tuple(ot), VariantData::Tuple(nt)) => self.items(&at, ot, nt),
                (VariantData::Record(of), VariantData::Record(nf)) => self.fields(&at, of, nf),
                (od, nd) => self.push(
                    Severity::Breaking,
                    format!("{at}payload {} -> {}", od.kind(), nd.kind()),
                ),
            }
        }
        for name in new.keys().filter(|k| !old.contains_key(*k)) {
            self.change(
                format!("variant `{name}` added"),
                true,
                false,
                (
                    "",
                    "a client that decodes the enum exhaustively (Swift, Kotlin, a TypeScript switch) has no case for it",
                ),
            );
        }
        let order = |vs: &[Variant]| vs.iter().map(|v| v.name.clone()).collect::<Vec<_>>();
        if old.keys().eq(new.keys()) && order(o) != order(n) {
            if *repr == EnumRepr::Untagged {
                self.change(
                    "variants reordered".to_owned(),
                    false,
                    true,
                    (
                        "serde tries untagged variants in order, so a value callers send may read as another variant",
                        "",
                    ),
                );
            } else {
                self.push(Severity::Compatible, "variants reordered");
            }
        }
    }
}

#[cfg(test)]
mod tests;
