"""The Python client for Calimero 1.0.

`Client` (also `CloudClient`, the name earlier releases used) talks to one
node of a Calimero 1.0 cluster. The routes are `calimero_client_py.openapi`,
generated from core's OpenAPI document, on a transport that seals each request
to the node's attested key (`calimero_client_py.sealed`); the attestation, the
sealed channel, the event streams and the keys the client signs with are the
native extension's (`calimero_client_py._native`), over core's Rust
`calimero-client`.
"""

from ._native import (
    VERSION,
    AdmissionRequired,
    CloudError,
    FeatureNotActive,
    InstancesFull,
    LoginRequired,
    PasskeySiteRefused,
    SoftPasskey,
    WrongNode,
    verify_job_receipt,
)
from .client import Client, CloudClient, Visitor, new_visitor_seed
from .open_app import (
    OpenAppStep,
    PasskeyCancelled,
    Workspace,
    with_workspace,
    workspace_from_path,
    workspace_switch_url,
)
from .products.calimero import Calimero
from .stream import StreamError

__all__ = [
    "AdmissionRequired",
    "Calimero",
    "Client",
    "CloudClient",
    "CloudError",
    "FeatureNotActive",
    "InstancesFull",
    "LoginRequired",
    "OpenAppStep",
    "PasskeyCancelled",
    "PasskeySiteRefused",
    "SoftPasskey",
    "StreamError",
    "Visitor",
    "Workspace",
    "WrongNode",
    "VERSION",
    "new_visitor_seed",
    "verify_job_receipt",
    "with_workspace",
    "workspace_from_path",
    "workspace_switch_url",
]
