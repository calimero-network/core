"""Files: the upload sessions, plain blobs and export grants of earlier releases are gone (#5807), so
a file reaches an app as a call's byte body; the `blobs` and `files-and-compute` cases
(`10_representative.py`) seed such files. What no case seeds is listed below."""

from __future__ import annotations

from upgrade_deep import not_covered

# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Blobs and files", "A public view (`#[app::public_view]`, `GET /apps/{app}/public/{method}`) of a release "
            "declaring `bytes.egress`",
            "the `publicView` ABI flag and the route exist only in the new release, so the release the upgrade path "
            "starts on has no component to seed one with, and a public view's answer is never stored. "
            "`tests/it/public_views.rs` covers the route, its refusals and its limits on one build")

not_covered("Blobs and files", "A view that answers a stream of byte parts (`bytes.answer-stream`, `Content-Type: "
            "application/vnd.calimero.stream`) and a call, view or timer that reads a file with `bytes.open`",
            "the `bytes.open` and `bytes.answer-stream` imports exist only in the new release, so the release the "
            "upgrade path starts on has no component to seed one with, and the stream is an answer, never stored. "
            "`tests/it/component_files/streamed_views.rs` covers the stream, its refusals, its cap and the read bounds on one build")
