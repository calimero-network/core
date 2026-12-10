"""
Calimero Client Python Library

A Python client for Calimero 1.0 clusters, over core's Rust `calimero-client`,
built with PyO3. `Client` is the preferred name of the client class;
`CloudClient` is the same class under the name earlier releases used.
"""

from importlib.metadata import version as _installed_version

# Declared once, in Cargo.toml (core's VERSION). The distribution is `mero-py`
# (it was `calimero-client-py`); the import names did not change.
__version__ = _installed_version("mero-py")
__author__ = "Calimero Network"
__email__ = "team@calimero.network"

from calimero_client_py import (
    Calimero,
    Client,
    CloudClient,
    CloudError,
    FeatureNotActive,
    LoginRequired,
    SoftPasskey,
    StreamError,
    Visitor,
    WrongNode,
    new_visitor_seed,
    verify_job_receipt,
)

__all__ = [
    "Calimero",
    "Client",
    "CloudClient",
    "CloudError",
    "FeatureNotActive",
    "LoginRequired",
    "SoftPasskey",
    "StreamError",
    "Visitor",
    "WrongNode",
    "new_visitor_seed",
    "verify_job_receipt",
]
