#!/usr/bin/env python3
"""Tests for check-api-compat.py: what it reads out of Rust and WIT, and what it lets through.

Both wrong answers matter: a removal it misses ships a break to every earlier client, and a
removal it invents blocks a change that broke nothing. Each case pins one rule.

    python3 scripts/tests/check-api-compat-test.py
"""

import contextlib
import datetime
import io
import importlib.util
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "check-api-compat.py"
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("check_api_compat", SCRIPT)
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)

ROUTER = """
pub fn router() -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/auth/keys/{key}", post(label).delete(revoke))
        .route(
            "/apps/{app}/upgrade",
            post(upgrade), // a comment: get(nothing)
        )
        .route(path, get(dynamic))
        .route("/metrics", axum::routing::get(plain))
}

#[cfg(test)]
mod tests {
    fn r() { Router::new().route("/test-only", get(x)); }
}
"""

API = """
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub app_id: String,
    #[serde(rename = "orgID")]
    pub org: String,
    #[serde(skip)]
    pub internal: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_write_ms: Option<u64>,
}

#[derive(Deserialize)]
struct Body { raw_name: String }

fn h() -> Value {
    json!({ "status": "ok", "nested": { "innerKey": format!("a: {}", 1) }, "list": [ { "item": 1 } ] })
}
"""

WIT_A = """package calimero:app@0.5.1;

interface state {
  get: func(key: list<u8>) -> option<list<u8>>; // a comment
}
"""


class Fake(c.Tree):
    """A tree of files held in a dict."""

    def __init__(self, files):
        super().__init__("fake")
        self.content = files

    def files(self, prefix):
        return sorted(f for f in self.content if f == prefix or f.startswith(prefix.rstrip("/") + "/"))

    def read(self, path):
        return self.content.get(path)


def tree(router=ROUTER, api=API, wit=WIT_A, abi=(1,), sdk_abi=1, deprecations="", version="1.0.0-rc.16", baseline=None):
    return Fake(
        {
            "compat.yaml": f"baseline: {baseline!r}\n".replace("None", "null").replace("'", '"'),
            "crates/node/src/api.rs": router + api,
            c.WIT: wit,
            c.ABI_HOST: f"pub const SUPPORTED_ABI_VERSIONS: &[u64] = &[{', '.join(map(str, abi))}];",
            c.ABI_SDK: f"const ABI_VERSION: u64 = {sdk_abi};",
            c.DEPRECATIONS: deprecations,
            c.WORKSPACE_MANIFEST: f'[workspace.metadata.workspaces]\nversion = "{version}"\n',
        }
    )


def removed(text):
    return ROUTER.replace(text, "")


FAILURES = []
COUNT = [0]


def case(name, got, want):
    COUNT[0] += 1
    if got != want:
        FAILURES.append(f"{name}:\n  got  {got!r}\n  want {want!r}")


case(
    "routes: one per method, multi-line and full paths, no test modules, no dynamic paths",
    c.routes_in(ROUTER),
    {"GET /health", "POST /auth/keys/{key}", "DELETE /auth/keys/{key}", "POST /apps/{app}/upgrade", "GET /metrics"},
)
case(
    "fields: json! keys at any depth, serde names as renamed, skipped fields left out",
    c.json_keys(API) | c.serde_fields(API),
    {"status", "nested", "innerKey", "list", "item", "appId", "orgID", "lastWriteMs", "raw_name"},
)
case("an unchanged tree passes", c.compare(tree(), tree()), [])
case("adding a route or field passes", c.compare(tree(), tree(api=API + 'fn x() { json!({ "added": 1 }); }')), [])
case(
    "a removed route fails",
    [p.split(":")[0] for p in c.compare(tree(), tree(router=removed('.route("/health", get(health))')))],
    ["route removed"],
)
case(
    "a removed method of a kept path fails",
    len(c.compare(tree(), tree(router=ROUTER.replace(".delete(revoke)", "")))),
    1,
)
case(
    "a field gone from the whole module fails",
    [p.split(":")[0] for p in c.compare(tree(), tree(api=API.replace('"innerKey"', '"inner"')))],
    ["JSON field no longer in the API"],
)
DEPRECATED = """
[[deprecated]]
route = "GET /health"
since = "1.0.0-rc.13"
date = 2026-01-01
remove_after = "1.0.0-rc.16"
replacement = "GET /healthz"
"""
case(
    "a deprecated route goes once its remove_after release is reached",
    c.compare(tree(deprecations=DEPRECATED), tree(router=removed('.route("/health", get(health))'))),
    [],
)
case(
    "not before",
    len(c.compare(tree(deprecations=DEPRECATED), tree(router=removed('.route("/health", get(health))'), version="1.0.0-rc.15"))),
    1,
)
DAY_89, DAY_90 = datetime.date(2026, 12, 29), datetime.date(2026, 12, 30)  # DEPRECATED_DAYS' date, 2026-10-01, plus 89 and 90 days
DEPRECATED_DAYS = DEPRECATED.replace("2026-01-01", "2026-10-01")
GONE = removed('.route("/health", get(health))')
case(
    "a removal 89 days after the deprecation is refused",
    [p.split(":")[0] for p in c.compare(tree(deprecations=DEPRECATED_DAYS), tree(router=GONE), removed_on=DAY_89)],
    ["route removed"],
)
case(
    "a removal 90 days after the deprecation passes",
    c.compare(tree(deprecations=DEPRECATED_DAYS), tree(router=GONE), removed_on=DAY_90),
    [],
)
case(
    "a field removal waits its days too",
    [p.split(":")[0] for p in c.compare(
        tree(deprecations='[[deprecated]]\nfield = "innerKey"\n' + DEPRECATED_DAYS.split("\n", 3)[3]),
        tree(api=API.replace('"innerKey"', '"inner"')),
        removed_on=DAY_89,
    )],
    ["JSON field no longer in the API"],
)
case(
    "a date rewritten in the same change does not age a deprecation",
    [p.split(":")[0] for p in c.compare(
        tree(deprecations=DEPRECATED_DAYS),
        tree(router=GONE, deprecations=DEPRECATED_DAYS.replace("2026-10-01", "2026-01-01")),
        removed_on=DAY_89,
    )],
    ["route removed", c.DEPRECATIONS],
)
case(
    "a remove_after rewritten in the same change does not release a deprecation",
    [p.split(":")[0] for p in c.compare(
        tree(deprecations=DEPRECATED_DAYS.replace("rc.16", "rc.19")),
        tree(router=GONE, deprecations=DEPRECATED_DAYS),
        removed_on=DAY_90,
    )],
    ["route removed", c.DEPRECATIONS],
)
case(
    "a deprecation entered in the same change as the removal allows nothing",
    [p.split(":")[0] for p in c.compare(tree(), tree(router=GONE, deprecations=DEPRECATED), removed_on=DAY_90)],
    ["route removed", c.DEPRECATIONS],
)
TIMED = DEPRECATED.replace("2026-01-01", "2026-01-01T00:00:00")
case("a deprecation date with a time is refused", any("TOML date" in p for p in c.check_entries(TIMED)), True)
case("a datetime date never ages a deprecation", c.aged(c.load_entries(TIMED)[0][0], DAY_90), False)
case(
    "a deprecation kept for fewer releases than the policy is refused",
    any("at least 3" in p for p in c.check_entries(DEPRECATED.replace("rc.13", "rc.14"))),
    True,
)
case(
    "a deprecation needs a date, a replacement and one name",
    len(c.check_entries('[[deprecated]]\nroute = "GET /x"\nfield = "y"\nsince = "1.0.0-rc.1"\nremove_after = "1.0.0-rc.9"\n')),
    3,
)
case(
    "a route under a version prefix is refused",
    [p.split(":")[0] for p in c.compare(tree(), tree(router=ROUTER.replace('"/health"', '"/v1/health"')))],
    ["route removed", "versioned route"],
)
CUTOVER = '[[cutover]]\nfield = "innerKey"\npr = 4999\nwhy = "renamed; mero-js follows in the same release"\n'
case(
    "a declared cutover lets a removal through at once",
    c.compare(tree(), tree(api=API.replace('"innerKey"', '"inner"'), deprecations=CUTOVER)),
    [],
)
case(
    "a cutover needs its PR and why",
    len(c.check_entries('[[cutover]]\nroute = "GET /x"\n')),
    1,
)
CUT_API = API.replace('"innerKey"', '"inner"')
CUTOVER_NEXT = CUTOVER + 'since = "2.0.0-rc.1"\n'
case(
    "a new cutover before a baseline passes",
    c.compare(tree(), tree(api=CUT_API, deprecations=CUTOVER)),
    [],
)
case(
    "a new cutover on a minor after the baseline is refused",
    [p.split(":")[0] for p in c.compare(tree(baseline="1.0.0", version="1.1.0"), tree(deprecations=CUTOVER, baseline="1.0.0", version="1.1.0"))],
    ["a new cutover ships only in a major release"],
)
case(
    "a new cutover in the next major passes",
    c.compare(tree(baseline="1.0.0", version="1.1.0"), tree(api=CUT_API, deprecations=CUTOVER_NEXT, baseline="1.0.0", version="2.0.0-rc.1")),
    [],
)
case(
    "a cutover already in the base is not new",
    c.compare(tree(deprecations=CUTOVER, baseline="1.0.0", version="1.1.0"), tree(deprecations=CUTOVER, baseline="1.0.0", version="1.1.0")),
    [],
)
AFTER = dict(baseline="1.0.0", version="1.1.0")
case(
    "a cutover from before the baseline allows no removal after it",
    [p.split(":")[0] for p in c.compare(tree(deprecations=CUTOVER, **AFTER), tree(api=CUT_API, deprecations=CUTOVER, **AFTER))],
    ["JSON field no longer in the API"],
)
case(
    "a cutover that ships after the baseline allows its removal",
    c.compare(
        tree(deprecations=CUTOVER_NEXT, baseline="1.0.0", version="2.0.0-rc.3"),
        tree(api=CUT_API, deprecations=CUTOVER_NEXT, baseline="1.0.0", version="2.0.0-rc.3"),
    ),
    [],
)
case("a cutover's since must be a release version", any("since" in p for p in c.check_entries(CUTOVER + 'since = "soon"\n')), True)
case(
    "a new deprecation dated another day than the change is refused",
    [p.split(":")[0] for p in c.compare(tree(), tree(deprecations=DEPRECATED), removed_on=datetime.date(2026, 3, 1))],
    [c.DEPRECATIONS],
)
DAY = datetime.date(2026, 3, 1)
for days, want in ((0, []), (7, []), (8, [c.DEPRECATIONS]), (-1, [c.DEPRECATIONS])):
    day = (DAY - datetime.timedelta(days=days)).isoformat()
    case(
        f"a new deprecation dated {days} days before the change: {'passes' if not want else 'refused'}",
        [p.split(":")[0] for p in c.compare(tree(), tree(deprecations=DEPRECATED.replace("2026-01-01", day)), removed_on=DAY)],
        want,
    )
case(
    "a new deprecation dated the day of the change passes",
    c.compare(tree(), tree(deprecations=DEPRECATED), removed_on=datetime.date(2026, 1, 1)),
    [],
)
case(
    "an edited deprecation must carry the day of the change too",
    [p.split(":")[0] for p in c.compare(
        tree(deprecations=DEPRECATED), tree(deprecations=DEPRECATED.replace("rc.19", "rc.21").replace("rc.16", "rc.18")), removed_on=datetime.date(2026, 3, 1)
    )],
    [c.DEPRECATIONS],
)
case(
    "a deprecation the base already holds keeps its date",
    c.compare(tree(deprecations=DEPRECATED), tree(deprecations=DEPRECATED), removed_on=datetime.date(2026, 3, 1)),
    [],
)
case(
    "a change that sets the baseline to null is refused",
    [p.split(":")[0] for p in c.compare(tree(**AFTER), tree(baseline=None, version="1.1.0"))],
    ["compat.yaml's baseline changed"],
)
case("the first baseline may be set by any change", c.compare(tree(), tree(baseline="1.0.0")), [])
case(
    "a baseline that is no final version is refused outside a release cut",
    [p.split(":")[0] for p in c.compare(tree(), tree(baseline="1.0.0-rc.1"))],
    ["compat.yaml's baseline changed"],
)
case(
    "moving a baseline that is set is refused outside a release cut",
    [p.split(":")[0] for p in c.compare(tree(**AFTER), tree(baseline="2.0.0", version="1.1.0"))],
    ["compat.yaml's baseline changed"],
)
case("a release cut may move the baseline", c.compare(tree(**AFTER), tree(baseline="2.0.0", version="1.1.0"), release_cut=True), [])
case(
    "clearing the baseline and adding a cutover in one change is refused",
    len(c.compare(tree(**AFTER), tree(api=CUT_API, deprecations=CUTOVER, baseline=None, version="1.1.0"))) >= 1,
    True,
)
case(
    "a first baseline below the version's major is refused",
    [p.split(":")[0] for p in c.compare(tree(), tree(baseline="0.9.0"))],
    ["the first baseline is below the version's major"],
)
case("a release cut may set the first baseline", c.compare(tree(), tree(baseline="1.0.0"), release_cut=True), [])
FORWARD_ONLY = "a release cut may only move the baseline forward to a final version"
for what, before, after in (
    ("clear it", tree(**AFTER), tree(baseline=None, version="1.1.0")),
    ("lower it", tree(baseline="2.0.0", version="2.0.0-rc.1"), tree(baseline="1.0.0", version="2.0.0-rc.1")),
    ("keep it and set it to a candidate", tree(**AFTER), tree(baseline="2.0.0-rc.1", version="1.1.0")),
    ("set a first baseline that is no final version", tree(), tree(baseline="1.0.0-rc.1")),
):
    case(
        f"a release cut may not {what}",
        [p.split(":")[0] for p in c.compare(before, after, release_cut=True)],
        [FORWARD_ONLY],
    )
STAGED = CUTOVER + 'since = "1.5.0"\n'
case(
    "a new cutover whose since is not this version is refused",
    [p.split(":")[0] for p in c.compare(tree(), tree(api=CUT_API, deprecations=STAGED))],
    [f"{c.DEPRECATIONS}"],
)
for since in ("1.0.0", "1.0.0-rc.16"):
    case(
        f"a new cutover whose since is {since} on this version passes",
        c.compare(tree(), tree(api=CUT_API, deprecations=CUTOVER + f'since = "{since}"\n')),
        [],
    )
case(
    "a cutover already in the base keeps a since of another version",
    c.compare(tree(deprecations=STAGED), tree(deprecations=STAGED)),
    [],
)
case(
    "a version below the baseline's major is an error, not a major move",
    [p.split(":")[0] for p in c.compare(tree(baseline="2.0.0", version="1.5.0"), tree(baseline="2.0.0", version="1.5.0"))],
    ["a version below the baseline"],
)
NEST = ROUTER.replace("Router::new()", 'Router::new()\n        .nest("/v1", inner())')
case(
    "a nest under a version prefix is refused",
    [p.split(":")[0] for p in c.compare(tree(), tree(router=NEST))],
    ["versioned route"],
)
case("a nest that is no version prefix passes", c.compare(tree(), tree(router=ROUTER.replace("Router::new()", 'Router::new()\n        .nest("/vault", inner())'))), [])
WIT_ADDED = WIT_A.replace("}\n", "  set: func(key: list<u8>, value: list<u8>);\n}\n")
case(
    "the WIT changed without its version fails",
    [p.split(" changed")[0] for p in c.compare(tree(), tree(wit=WIT_ADDED))],
    [c.WIT],
)
case("an additive WIT change with a patch bump passes", c.compare(tree(), tree(wit=WIT_ADDED.replace("0.5.1", "0.5.2"))), [])
case("a WIT comment or blank line needs no bump", c.compare(tree(), tree(wit=WIT_A.replace("// a comment", "// reworded") + "\n")), [])
WIT_REMOVED = "package calimero:app@0.5.2;\n\ninterface state {\n}\n"
case(
    "a removal in a patch bump fails",
    any("patch is additive only" in p for p in c.compare(tree(), tree(wit=WIT_REMOVED))),
    True,
)
case(
    "a removal with a minor bump still needs a declared cutover",
    any("cutover" in p for p in c.compare(tree(), tree(wit=WIT_REMOVED.replace("0.5.2", "0.6.0")))),
    True,
)
case(
    "with the cutover it passes",
    c.compare(
        tree(),
        tree(wit=WIT_REMOVED.replace("0.5.2", "0.6.0"), deprecations='[[cutover]]\nwit = "0.6.0"\npr = 1\nwhy = "x"\n'),
    ),
    [],
)
WIT_UNRELEASED = WIT_ADDED.replace("0.5.1", "0.5.2")
case(
    "a WIT back to the release's withdraws a patch no release shipped",
    c.compare(tree(wit=WIT_UNRELEASED), tree(), released=tree()),
    [],
)
case(
    "a WIT that is not the release's still needs its version",
    len(c.compare(tree(wit=WIT_UNRELEASED), tree(wit=WIT_REMOVED.replace("0.5.2", "0.5.1")), released=tree())),
    1,
)
case(
    "the release's lines under another version are not the release's WIT",
    len(c.compare(tree(wit=WIT_UNRELEASED), tree(), released=tree(wit=WIT_A.replace("0.5.1", "0.5.0")))),
    1,
)
case(
    "without the release to compare, going back still fails",
    len(c.compare(tree(wit=WIT_UNRELEASED), tree())),
    1,
)
case("an ABI version dropped fails", len(c.compare(tree(abi=(1, 2)), tree(abi=(2,), sdk_abi=2))), 1)
case("a new ABI version kept beside the old passes", c.compare(tree(), tree(abi=(1, 2), sdk_abi=2)), [])
case("the SDK's ABI must be one the host supports", len(c.compare(tree(), tree(sdk_abi=2))), 1)
case("rc releases count by rc number", c.releases_between("1.0.0-rc.15", "1.0.0-rc.18"), 3)
case("final releases count by minor", c.releases_between("1.0.0", "1.3.0"), 3)
case("an rc sorts before its release", c.version_key("1.0.0-rc.9") < c.version_key("1.0.0-rc.10") < c.version_key("1.0.0"), True)

# main hands compare the day of HEAD's commit.
git_day = datetime.date.fromisoformat(c.git("log", "-1", "--format=%cs", "HEAD").strip())
case("head_date is the day of HEAD's commit", c.head_date(), git_day)
seen = []
real_compare, real_head_date, real_release_tree, real_argv = c.compare, c.head_date, c.release_tree, sys.argv
sentinel = datetime.date(2001, 2, 3)
c.compare = lambda *a, **k: seen.append((a, k)) or []
c.head_date = lambda: sentinel
c.release_tree = lambda v: None
sys.argv = ["check-api-compat.py", "--base", "HEAD"]
with contextlib.redirect_stdout(io.StringIO()):
    c.main()
c.compare, c.head_date, c.release_tree, sys.argv = real_compare, real_head_date, real_release_tree, real_argv
case("main passes head_date to compare", sentinel in [*seen[0][0], *seen[0][1].values()], True)

# The real tree: something to compare, and nothing a test module declares.
real = c.Tree(None)
case("this tree has routes", len(c.routes(real)) > 100, True)
case("this tree's own deprecations file is well formed", c.check_entries(real.read(c.DEPRECATIONS)), [])

if FAILURES:
    print("\n".join(FAILURES))
    sys.exit(1)
print(f"check-api-compat: {COUNT[0]} cases pass")
