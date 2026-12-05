"""Files: the upload sessions, plain blobs and export grants of earlier releases are gone (a cutover
that reads no earlier data), so no case seeds a file by upload; what remains is listed below."""

from __future__ import annotations

from upgrade_deep import not_covered

# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Blobs and files", "A public view (`#[app::public_view]`, `GET /apps/{app}/public/{method}`) of a release "
            "declaring `bytes.egress`",
            "the `publicView` ABI flag and the route exist only in the new release, so the release the upgrade path "
            "starts on has no component to seed one with, and a public view's answer is never stored. "
            "`tests/it/public_views.rs` covers the route, its refusals and its limits on one build")

not_covered("Blobs and files", "A call that carries a byte body (`POST /apps/{app}/methods/{method}` with a non-JSON body, "
            "`#[app::accepts_body]`, WIT `bytes.body`)",
            "the call entry gains an optional `body` that only the new release writes, and the `bytes` import exists "
            "only in the new release, so the release the upgrade path starts on has no such call to seed and "
            "refuses an app built against the import. "
            "`tests/it/component_files/bytes_bodies.rs` covers the call, its refusals and its retention on one build")

not_covered("Blobs and files", "A view that answers a stream of byte parts (`bytes.answer-stream`, `Content-Type: "
            "application/vnd.calimero.stream`) and a call, view or timer that reads a file with `bytes.open`",
            "the `bytes.open` and `bytes.answer-stream` imports exist only in the new release, so the release the "
            "upgrade path starts on has no component to seed one with, and the stream is an answer, never stored. "
            "`tests/it/component_files/streamed_views.rs` covers the stream, its refusals, its cap and the read bounds on one build")

not_covered("Blobs and files", "A member's stream on the app's own page under the release's `bytes.egress` declaration "
            "alone (no switch), logged and limited per caller",
            "the rule is read at each stream start and re-check and stores nothing new, the stream is an answer, never "
            "stored, and the upgrade path's cluster serves no app pages (no `apps_domain`) to sign in on. "
            "`tests/it/bytes_egress/streams.rs` covers it on one build, an upgrade from a release that declares nothing "
            "to one that declares it included, and `tests/it/bytes_egress/cuts.rs` the cut on a release change")
