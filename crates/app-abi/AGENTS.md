# calimero-app-abi - an app's ABI for clients: OpenAPI, typed clients, breaking changes

An app built with `calimero-sdk` carries a description of itself, its **ABI**, in the
`calimero:abi` custom section of its component. This crate reads that description and turns it
into everything a caller needs: an OpenAPI document, typed clients in five languages, and a
verdict on whether a new release breaks the old one's callers.

## Package Identity

- **Crate**: `calimero-app-abi` (`publish = false`), a library with no I/O beyond [`load`](src/load.rs).
- **Used by**:
  - `calimero-node`: `GET /apps/{app}/openapi.json` (`crates/node/src/api/apps.rs`).
  - `meroctl`, through `calimero-app-build` and `meroctl-sign`: `app codegen`, `app abi diff|show`,
    `app sign|pack --previous`, and the `uses` clients an app's `build.rs` writes.
- **Docs**: [App interface](../../docs/src/content/docs/build/app-abi.mdx) (the format, the
  OpenAPI mapping and its type table, the breaking-change rules),
  [Typed clients for your app](../../docs/src/content/docs/build/guides/typed-clients.mdx).
- **Not its job**: deciding access. The node's own reader, `calimero_app_host::Abi`, keeps only
  what it enforces; this one keeps everything and is for clients and tools.

## The big picture

```mermaid
flowchart LR
    subgraph inputs["What the developer has"]
        json[".abi.json / node's<br/>{ bundle, abi } answer"]
        wasm[".wasm component"]
        mpk[".mpk bundle"]
        manifest["manifest.json<br/>+ artifacts"]
    end

    load["load<br/>(capped at MAX_INPUT_BYTES)"]
    abi["abi::AppAbi<br/>methods · state · errors<br/>events · types"]
    ty["ty::Type<br/>parsed type strings"]

    json & wasm & mpk & manifest --> load --> abi
    ty -. every param, result,<br/>field is one .-> abi

    abi --> openapi["openapi::document<br/>OpenAPI 3.1"]
    abi --> codegen["codegen<br/>TypeScript · Python<br/>Swift · Kotlin"]
    abi --> rust["codegen::rust::uses_module<br/>app → app Rust client"]
    abi --> diff["diff::diff<br/>old vs new → Report"]

    openapi --> node["merod<br/>GET /apps/{app}/openapi.json"]
    codegen --> codegencli["meroctl app codegen"]
    rust --> build["app's build.rs<br/>(calimero-app-build uses)"]
    diff --> sign["meroctl app abi diff,<br/>app sign | pack --previous"]
```

Every output reads the same `AppAbi` and names its types through the same `names` module, so
`Page<Booking>` is `Page_Booking` in the OpenAPI document and in every client.

## Source map

```text
src/
├── lib.rs              crate docs, module list
├── abi.rs              AppAbi::from_json, Method, Kind, State, TypeDef, Shape, VariantData
├── abi/wire.rs         Wire: the one place that tells a call, byte-body call, view, stream view and public stream view apart
├── ty.rs               Type::parse (ABI type strings), Int, Display round-trip
├── names.rs            pascal, type_name, Names (collision-free type names), *_name helpers
├── load.rs             JSON, .wasm (incl. nested core module), .mpk, manifest.json → Loaded
├── openapi.rs          document(): the OpenAPI 3.1 document, sorted keys
├── codegen.rs          public entry points: typescript(), python(), swift(), kotlin(), Target
├── codegen/
│   ├── ident.rs        Swift + Kotlin shared: sanitize, escaped, quoted, Scope, payloads
│   ├── typescript.rs   class over mero-js (typescript/bytes.rs: the byte methods)
│   ├── python.rs       class over calimero-client-py
│   ├── swift.rs        struct over swift-sdk (MeroKit)
│   ├── kotlin.rs       class over kotlin-sdk (mero-core)
│   └── rust.rs         uses_module(): the `uses` client one app calls another through
├── diff.rs             diff(): methods, errors, events, state; Report, Severity, widens()
├── diff/shapes.rs      the `types` section, compared in the direction each type travels
└── test_support.rs     (cfg(test)) abi(json), empty_abi()

src/<module>/tests.rs   each module's unit tests, declared `#[cfg(test)] mod tests;`
tests/golden.rs         fixtures → every output, against tests/golden/
tests/fixtures/         ABIs of apps/kv-store, apps/rooms, apps/forum, and a crafted kitchen-sink
tests/golden/           the pinned outputs
tests/ts, tests/py      the TypeScript / Python goldens against the published clients
tests/native/           the Swift / Kotlin goldens compiled and round-tripped
```

## Reading an ABI: `abi` and `ty`

```mermaid
classDiagram
    class AppAbi {
        abi_version: u64
        world: Option~String~
        methods: name → Method
        state: State
        errors: code → Fields
        events: name → Fields
        types: name → TypeDef
        shape_of(Type) TypeDef + args
        client_methods()
        all_events()
    }
    class Method {
        kind: Kind
        params: (name, Type)*
        returns: Type
        confirm, public, allow_apps, ...
        client_callable()
        runs_as_view()
    }
    class TypeDef {
        params: T, U, ...
        shape: Shape
        instantiate(args) Shape
    }
    class Shape {
        <<enum>>
        Record(Field*)
        Newtype(Type)
        Tuple(Type*)
        Unit
        Enum(EnumRepr, Variant*)
    }
    class EnumRepr {
        <<enum>>
        External
        Internal(tag)
        Adjacent(tag, content)
        Untagged
    }
    AppAbi --> Method
    AppAbi --> TypeDef
    TypeDef --> Shape
    Shape --> EnumRepr
```

- `AppAbi::from_json` reads the ABI whole, free-form keys included (`params`, `returns`, `errors`,
  `events`, `types`), or the node's `{ bundle, abi }` answer. Unknown keys are ignored, as the
  node ignores them.
- `types` holds each app type's `TypeDef`; `AppAbi::shape_of` instantiates a generic one
  (`Page<Item>`). A type it does not list, or an entry that does not read, stays unknown and
  every client types it as any JSON.
- `Method::client_callable` (a call or view not reserved for the node or the app's actions)
  decides what gets an operation and a client method; `Method::runs_as_view` (a view without
  `confirm`) is the rule `component_intents` and `api::app_method` apply in the node.
- `ty::Type::parse` reads the SDK's spellings (`option<T>`, `list<T>`, `tuple<..>`, `bytes`) and
  the Rust ones `abi_type` leaves (`BTreeMap<String,u32>`, `[u8;32]`). Anything else is
  `Type::Named`, never an error, so a newer SDK's ABI stays readable.

### The JSON forms

The SDK decides how each type is written; every output follows it.

| ABI type | JSON | Note |
| --- | --- | --- |
| `u64`, `i64` | decimal string | `Type::has_string_form`; JavaScript numbers are exact only to 2^53 |
| `bytes` (`Vec<u8>`, `list<u8>`) | base64url, no padding | `Type::has_string_form` |
| `u64_number`, `i64_number` | JSON number | `Int::U64Number` / `Int::I64Number`, for an `#[abi(plain)]` field |
| `byte_list` | array of numbers | `List(Int(U8))`; displays as `byte_list` since `list<u8>` reads as `bytes` |
| `option<T>` | value or `null` | a caller may leave it out: the SDK reads missing as `None` |
| app type | its `Shape` | serde's tagging: external, internal, adjacent, untagged |

The SDK converts a string form only at the top level of an argument, result or field (or
directly inside its `Option`); deeper, the generators keep the wire type (Swift's
`DecimalString`) or refuse to generate (Rust `uses`).

## Writing the OpenAPI document: `openapi`

```mermaid
flowchart TB
    m["each client_callable method"] --> op["POST /apps/{app}/methods/{name}<br/>operationId = name, tag call | view"]
    op --> req["request: { args, ... }<br/>(the /intents or /views envelope without method)"]
    op --> ok["200: { result: returns, ... }"]
    op --> e422["422 APP_ERROR: the app's errors"]
    op --> e412["412 CONFIRM_REQUIRED<br/>(confirm methods only)"]
    ev["events + ActionFailed<br/>(AppAbi::all_events)"] --> get["GET /apps/{app}/events<br/>event frames"]
    ty["each named type reached"] --> schema["components/schemas"]
```

The document is `openapi::sorted`, so the same ABI gives the same bytes whatever serde_json's
features. Every request travels inside the node's sealed channel, which is why the typed
clients sit on the SDK clients rather than on plain HTTP.

## Writing clients: `codegen`

```mermaid
flowchart LR
    abi["AppAbi"] --> names["names::Names<br/>reserve the file's own names,<br/>then hand out type names"]
    names --> gen{{"one generator per language"}}
    gen --> ts["TypeScript<br/>mero-js"]
    gen --> py["Python<br/>calimero-client-py"]
    gen --> sw["Swift<br/>swift-sdk MeroKit ≥ 2.0"]
    gen --> kt["Kotlin<br/>kotlin-sdk mero-core ≥ 2.0"]
    ident["codegen::ident<br/>sanitize · escaped · quoted<br/>Scope · payloads"] -.-> sw & kt
```

Each generator follows the same steps:

1. Reserve the names the file declares or imports (`Names::reserve`), so an app type named like
   one is renamed (`Error` → `ErrorType`).
2. Write one method per `client_callable` method, typing each parameter and result. Every type
   met is recorded.
3. Write the app's events and errors (`Event` / `Refusal` in Swift and Kotlin), each with an
   `unknown` case for what a newer release adds.
4. Declare each described type met, and the ones their shapes name, until none is new.

| Client | Transport | What it writes |
| --- | --- | --- |
| TypeScript | `client.apps.call` / `.view` / `.events` (mero-js) | `KvStoreClient<T extends AppCallTransport = AppTransport>` implementing `KvStoreApi`; `raw` methods (`KvStoreRawApi`, or `rawAnswers` when the app has a method `raw`) answer `CallAnswer<T>` / `ViewAnswer<T>`; an `after` hook runs after every request; `InitArgs` when `init` takes parameters |
| Python | `client.json.apps.call` / `.view` (calimero-client-py) | a class with snake_case keyword arguments; `TypedDict`s, with fields the JSON may leave out in a `total=False` part |
| Swift | `CalimeroClient` (`callJSON`, `callConfirmed`, `viewJSON`) or a `InstanceContractCalling` | one `struct` with events, errors and types nested; `UInt64` / `Int64` / `Data` written by `DecimalString` / `Base64URL`; hand-written `init(from:)` / `encode(to:)` per serde tagging, `indirect` or `@Indirect` where a type holds itself |
| Kotlin | `CalimeroClient.apps.method` or a `InstanceContractCalling` | one class with events, errors and types nested; `U64AsString` / `I64AsString` / `Base64Url` serializers; data classes and sealed interfaces with a hand-written serializer in the companion, annotated `@Serializable(with = ..)` so `serializer<T>()` finds it |

- **Swift and Kotlin transports**: over a signed-in `CalimeroClient`, every method runs. Over a
  `InstanceContractCalling` (`MeroInstanceBackend.contract`, or a test double), calls and views run, and
  `confirm` methods, the event stream and an explicit idempotency key throw.
- **Undescribed types**: an app type without a shape is `JSONValue` in Swift (a nested alias) and
  `JsonElement` in Kotlin (no alias: a top-level one would clash with app types in the package).
- **Kotlin and the serialization plugin**: `KotlinOptions::serialization_plugin`
  (`--kotlin-serialization-plugin`) leaves the companion's `serializer()` to the
  kotlinx.serialization plugin, which would clash with a hand-written one.
- **Optional arguments**: every client leaves an unset optional argument out. TypeScript sends
  `args` as given; Python, Swift and Kotlin skip `None` / `nil` / `null`.

### App-to-app calls: `codegen::rust`

```mermaid
sequenceDiagram
    participant B as app's build.rs
    participant U as calimero-app-build uses::generate
    participant R as codegen::rust::uses_module
    B->>U: calimero.lock + vendored ABIs
    U->>R: [(Use, AppAbi)] per reference
    R-->>B: pub mod uses { pub mod name { Client, Error, types } pub fn name() }
    Note over B: app code: uses::kv()?.get(&key).await
```

- A `Client` (`linked()`, `at(id)`, `send()`) has one method per method `codegen::rust::callable`
  admits: `client_callable`, no `confirm`, a non-empty `allowApps`, and one of the reference's
  `methods` when it lists any.
- Calls and views answer `calimero_sdk::xcall::Pending` futures, which the SDK's executor
  batches; `Sender` (`send()`) uses `env::xcall` for fire-and-forget messages.
- Arguments are borrowed in the signature and serialized by a local `Args` struct.
- The module declares:
  - every described type, with serde derives through `calimero_sdk::__private::serde` and a box
    around a field that holds its own type inline;
  - each type the ABI names without a shape, as `serde_json::Value`;
  - `Error`: the target's errors (decoded from `XcallFailed { code, fields }` through a private
    `__Wire` enum) plus `Other(AppError)`, converting back to the same shape for `?`.
- A `u64`, `i64` or `bytes` at the top level goes through `calimero_sdk::json`'s `with` modules.
  Nested, it fails generation.
- An app type named like one the module declares (`Client`, `Error`, `Sender`, ..) gets `_`
  appended.

## Checking compatibility: `diff`

```mermaid
flowchart TB
    old["old AppAbi"] & new["new AppAbi"] --> d["diff::diff"]
    d --> methods["methods<br/>params may widen · results may narrow<br/>access flags: public, confirm, allowApps, ..."]
    d --> payloads["errors and events<br/>(read by clients: may narrow)"]
    d --> state["state<br/>removed field or new collection kind<br/>without a version bump → state_error"]
    d --> shapes["diff::shapes<br/>each app type, in the direction it travels"]
    methods & payloads & state & shapes --> report["Report<br/>changes: Breaking | Compatible<br/>state_error"]
```

`diff::shapes` works out each app type's direction from where the old ABI uses it:

| Direction | Where the old ABI uses it | Rule |
| --- | --- | --- |
| **sent** | a parameter of a method called from outside | may widen: accept every old value |
| **read** | a result, error or event | may narrow: stay within the old shape |
| **both** | both of the above | must hold both |

`meroctl app sign|pack --previous` (through `meroctl-sign`) refuses to sign a release whose report has a `state_error`.

## Rules

- The JSON forms in the type table (u64/i64 decimal strings, bytes base64url) are the SDK's
  (`crates/sdk-macros/src/types.rs`; see
  [Types](https://calimero-network.github.io/core/build/app-abi/#types)). Change them only
  together with the SDK.
- Generated output is pinned by golden files: `tests/fixtures/<app>.abi.json` against
  `tests/golden/<app>.{openapi.json,ts,py,swift,kt}`. The kitchen-sink also pins
  `kitchen-sink.plugin.kt` (the Kotlin client for the serialization plugin) and
  `kitchen-sink.uses.rs` (the Rust `uses` client, every method opened to apps). To refresh a
  fixture from a build, extract the component's `calimero:abi` section.
- The goldens must run against the published clients, which the golden test cannot see.
  `tests/ts` type-checks every golden `.ts` against mero-js (pinned `^33`) and runs them on a
  test double. `tests/py` imports every golden `.py` with calimero-client-py, binds each call to
  the real client's signature, then runs mypy. `app-abi-clients.yml` runs both on a change to
  this crate. Bump the pins when a client's major version moves.
- The Swift and Kotlin goldens must compile with warnings as errors against the SDK releases
  they target. The kitchen-sink's types must round-trip their JSON (`tests/native/swift`,
  `tests/native/kotlin`), covering every enum tagging style, records, recursive and generic
  types and `serializer<T>()`. Kotlin is checked twice: without the plugin, and `*.plugin.kt`
  with it. `.github/workflows/app-abi-native-clients.yml` runs
  `scripts/check-app-abi-clients.py swift|kotlin` (macOS / Android SDK) on a change here. A new
  SDK release moves `SWIFT_SDK_VERSION` / `KOTLIN_SDK_REF` there.
- Unit tests live beside their module in `src/<module>/tests.rs`, declared with
  `#[cfg(test)] mod tests;`. Read a test ABI with `test_support::abi(json!(..))`.
- A helper two generators share goes in `codegen/ident.rs` (Swift and Kotlin naming), `names.rs`
  (type names for every output), or as a method on the ABI model (`VariantData::arity`,
  `Shape::types`, `Type::has_string_form`), never copied.

## Common changes

| To | Touch |
| --- | --- |
| read a new ABI key | `abi.rs` (and its `tests.rs`), then each output that shows it |
| support a new type spelling | `ty.rs` `Parser::known`, then each generator's type mapping |
| change a client's output | its `codegen/<lang>.rs`, then `UPDATE_GOLDEN=1` and review the golden diff |
| add a breaking-change rule | `diff.rs` (methods, payloads, state) or `diff/shapes.rs` (types), with a test |
| add a language | a `codegen/<lang>.rs`, an entry point in `codegen.rs`, a golden per fixture in `tests/golden.rs` |

## Verify

```bash
cargo test -p calimero-app-abi
cargo clippy -p calimero-app-abi --all-targets -- -D warnings
UPDATE_GOLDEN=1 cargo test -p calimero-app-abi --test golden   # then review the diff
(cd tests/ts && npm ci && npm run check)                         # the goldens against mero-js
(cd tests/py && pip install -r requirements.txt && python smoke.py \
  && mypy --strict --follow-untyped-imports ../golden/*.py)     # against calimero-client-py
```
