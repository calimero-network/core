"""Opening an app from a deployment in one call (`Client.open_app`).

A stranger signs up through the deployment and lands in an instance of their
own; a returning person lands in theirs, or picks one of several. The flow
shows nothing: each call answers the step the caller shows next, an
`OpenAppStep` whose `state` is one of

- `open`: instance `app_id` (`app` as `GET /apps` lists it, `signed_up`);
- `pick`: several instances (`apps`); `choose(app_id)` answers its `open`;
- `needs_admission`: the deployment takes new accounts only with a gate's
  admission bound to the new passkey (`registration`); nothing was made. Run
  the gate's step, then `retry(admission)`, which finishes the same sign-up;
- `full`: the deployment holds as many instances as it may now (`error`);
- `cancelled` (`step`: `sign_in` or `sign_up`): the passkey raised
  `PasskeyCancelled`;
- `no_deployment`: no instance, and no deployment to create one from.

A Python program has no page path: the instance to open is `workspace`, kept
by the caller (`workspace_from_path` reads one from a link's `/w/{appId}`).

A person with no instance gets one the session creates itself: a session
opened on the package's frontend creates instances of that package, and the
consent page would refuse a passkey made on the app's page.

Core's shapes: `GET /apps?package=` (`AppEntry`, every page) and `POST /apps`
with `{package, deployment, name, newOrg}` (`AppCreated`). See
https://calimero-network.github.io/core/protocol/sessions-and-authority/
and https://calimero-network.github.io/core/protocol/identities/#registered-origins
"""

import base64
import re
from dataclasses import dataclass, field
from typing import Any, Callable, Dict, List, Optional
from urllib.parse import quote, unquote

from ._native import AdmissionRequired, CloudError, InstancesFull
from .paging import all_pages

__all__ = [
    "OpenAppStep",
    "PasskeyCancelled",
    "Workspace",
    "open_app",
    "with_workspace",
    "workspace_from_path",
    "workspace_switch_url",
    "workspaces",
]

# The path segment that keeps the chosen workspace: `…/w/{appId}`.
_WORKSPACE_SEGMENT = re.compile(r"/w/([^/?#]+)")


class PasskeyCancelled(Exception):
    """Raised by a passkey's `create` or `get` when the person dismissed the
    prompt: `open_app` answers it as the `cancelled` step."""


def workspace_from_path(path: str) -> Optional[str]:
    """The workspace (an instance's app id) `path` keeps, from its
    `/w/{appId}` segment, or `None`. The segment may follow a version
    (`/1.0.0/w/{appId}`)."""
    match = _WORKSPACE_SEGMENT.search(path)
    if match is None:
        return None
    return unquote(match.group(1), errors="strict") or None


def with_workspace(path: str, app_id: str) -> str:
    """`path` keeping workspace `app_id`: its `/w/{…}` segment replaced, or
    `w/{app_id}` added after it (`/1.0.0/` → `/1.0.0/w/{app_id}`)."""
    segment = "/w/" + quote(app_id, safe="")
    if _WORKSPACE_SEGMENT.search(path):
        return _WORKSPACE_SEGMENT.sub(lambda _: segment, path, count=1)
    return path.rstrip("/") + segment


def workspace_switch_url(app_id: str, deployment: Optional[str] = None) -> str:
    """Where a served page sends the person to switch to workspace `app_id`:
    `/app/{appId}/w/{appId}` on the same host (the node serves the frontend of
    the release that instance runs), with `?deployment=` when given."""
    ident = quote(app_id, safe="")
    query = f"?deployment={quote(deployment, safe='')}" if deployment else ""
    return f"/app/{ident}/w/{ident}{query}"


@dataclass
class Workspace:
    """One workspace a switcher lists: an instance of the package."""

    app_id: str
    name: str
    org: str
    deployment: Optional[str]
    app: Dict[str, Any]
    # The organization's name, where `Client.workspaces(org_names=True)` could read it.
    org_name: Optional[str] = None


@dataclass
class OpenAppStep:
    """What the caller shows next, as `Client.open_app` answers it (`state`
    names the step; the module's docstring lists them and their fields)."""

    state: str
    app_id: Optional[str] = None
    app: Optional[Dict[str, Any]] = None
    signed_up: bool = False
    apps: List[Dict[str, Any]] = field(default_factory=list)
    error: Optional[CloudError] = None
    registration: Any = None
    step: Optional[str] = None
    _choose: Optional[Callable[[str], "OpenAppStep"]] = field(default=None, repr=False)
    _retry: Optional[Callable[[str], "OpenAppStep"]] = field(default=None, repr=False)

    def choose(self, app_id: str) -> "OpenAppStep":
        """`pick`: open `app_id`, one of `apps`."""
        if self._choose is None:
            raise ValueError(f"choose is a pick's, not {self.state}'s")
        return self._choose(app_id)

    def retry(self, admission: str) -> "OpenAppStep":
        """`needs_admission`: finish the same sign-up with the gate's `admission`."""
        if self._retry is None:
            raise ValueError(f"retry is needs_admission's, not {self.state}'s")
        return self._retry(admission)


def _apps(client: Any, package: str) -> List[Dict[str, Any]]:
    """Every instance of `package` the session reaches: `GET /apps?package=`,
    every page."""
    apps = all_pages(lambda **q: client._op("app_list", query=q), package=package)
    return [a for a in apps if isinstance(a, dict)]


def _refused_as(error: CloudError, *codes: str) -> bool:
    """A `400` refusal with one of `codes`."""
    return error.args[1:2] == (400,) and error.args[2:3] in [(c,) for c in codes]


def _b64url(text: str) -> bytes:
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def _sign_in(client: Any, passkey: Any, origin: Optional[str]) -> None:
    """`Client.sign_in`, through the client (so a stand-in client can answer it)."""
    client.sign_in(passkey, origin)


def workspaces(
    client: Any, package: str, *, org_names: bool = False
) -> List[Workspace]:
    """`Client.workspaces`."""
    apps = _apps(client, package)
    names: Dict[str, str] = {}
    if org_names:
        for org in dict.fromkeys(a.get("org") for a in apps):
            if not isinstance(org, str):
                continue
            try:
                found = client._op("org_get", org, query={"limit": 1})
            except CloudError:
                continue  # not readable with this session: the switcher shows the id
            if isinstance(found, dict) and isinstance(found.get("name"), str):
                names[org] = found["name"]
    return [
        Workspace(
            app_id=a.get("appId", ""),
            name=a.get("name", ""),
            org=a.get("org", ""),
            deployment=a.get("deployment"),
            app=a,
            org_name=names.get(a.get("org", "")),
        )
        for a in apps
    ]


def open_app(
    client: Any,
    passkey: Any,
    package: str,
    *,
    deployment: Optional[str] = None,
    start: str = "sign_in",
    name: str = "",
    invite: Optional[str] = None,
    admission: Optional[str] = None,
    origin: Optional[str] = None,
    install: Optional[Dict[str, Any]] = None,
    workspace: Optional[str] = None,
) -> OpenAppStep:
    """`Client.open_app`.

    `install`: `{"name"?, "new_org"?, "org"?, "init_args"?}` for the
    instance created for a person who has none (`POST /apps`): its name
    (default: the package), the new organization made with it (default
    `{"name": <the instance's name>}`; `None` asks for none: the person's only
    organization, or a new one when they are in none), an organization the
    person is in to put it in instead, and its `init` arguments. A release
    that takes no new organization (`400 ORG_INSTANCE`) gets the person's only
    one, one that makes its own (`400 STANDALONE_INSTANCE`) is named none, and
    a person in several organizations naming none (`400 ORG_REQUIRED`) gets a
    new one.
    """
    if start not in ("sign_in", "sign_up"):
        raise ValueError("start is sign_in or sign_up")
    state = {"signed_up": False}
    install = install or {}

    def opened(app_id: str, apps: List[Dict[str, Any]]) -> OpenAppStep:
        app = next((a for a in apps if a.get("appId") == app_id), None)
        return OpenAppStep("open", app_id=app_id, app=app, signed_up=state["signed_up"])

    def after_sign_in() -> OpenAppStep:
        apps = _apps(client, package)
        if workspace and any(a.get("appId") == workspace for a in apps):
            return opened(workspace, apps)
        if len(apps) == 1:
            return opened(apps[0].get("appId", ""), apps)
        if len(apps) > 1:

            def choose(app_id: str) -> OpenAppStep:
                if not any(a.get("appId") == app_id for a in apps):
                    raise ValueError(f"{app_id} is not one of the instances offered")
                return opened(app_id, apps)

            return OpenAppStep("pick", apps=apps, _choose=choose)
        return create()

    def create() -> OpenAppStep:
        """No instance yet: the session, bound to this package's frontend,
        creates one itself."""
        if not deployment:
            return OpenAppStep("no_deployment")
        instance = install.get("name") or package
        new_org = install["new_org"] if "new_org" in install else {"name": instance}
        base: Dict[str, Any] = {
            "package": package,
            "deployment": deployment,
            "name": instance,
        }
        if install.get("init_args") is not None:
            base["initArgs"] = install["init_args"]
        org = install.get("org")
        if org:
            first = {**base, "org": org}
        elif new_org:
            first = {**base, "newOrg": new_org}
        else:
            first = base

        def send(body: Dict[str, Any]) -> OpenAppStep:
            made = client._op("app_create", body=body)
            app_id = made.get("appId") if isinstance(made, dict) else None
            if not isinstance(app_id, str):
                raise ValueError("POST /apps answers appId")
            return opened(app_id, _apps(client, package))

        try:
            try:
                return send(first)
            except CloudError as error:
                if not _refused_as(
                    error, "ORG_REQUIRED", "STANDALONE_INSTANCE", "ORG_INSTANCE"
                ):
                    raise
                code = error.args[2]
                # A standalone release makes an organization of its own: name none.
                if "org" in first and code == "STANDALONE_INSTANCE":
                    return send({**base, "newOrg": new_org} if new_org else base)
                # In several organizations and none named: a new one for the instance.
                if first is base and code == "ORG_REQUIRED":
                    return send({**base, "newOrg": {"name": instance}})
                # A release whose instances go into an organization the person
                # is in: their only one.
                if "newOrg" in first and code == "ORG_INSTANCE":
                    return send(base)
                raise
        except InstancesFull as error:
            return OpenAppStep("full", error=error)

    def sign_up() -> OpenAppStep:
        begin = client._sign_up_begin(name, origin, invite, deployment)
        try:
            registration = passkey.create(begin["options"])
        except PasskeyCancelled:
            return OpenAppStep("cancelled", step="sign_up")

        def finish(with_admission: Optional[str]) -> OpenAppStep:
            try:
                client._sign_up_finish(
                    passkey,
                    begin["challengeId"],
                    registration,
                    invite,
                    deployment,
                    with_admission,
                )
            except AdmissionRequired as error:
                return OpenAppStep(
                    "needs_admission",
                    error=error,
                    registration=registration,
                    _retry=finish,
                )
            state["signed_up"] = True
            return after_sign_in()

        return finish(admission)

    if client.session() is not None:
        return after_sign_in()
    if start == "sign_up":
        return sign_up()
    try:
        _sign_in(client, passkey, origin)
    except PasskeyCancelled:
        return OpenAppStep("cancelled", step="sign_in")
    except CloudError as error:
        if error.args[2:3] == ("PASSKEY_UNKNOWN_HERE",):
            return sign_up()
        # `PasskeySiteRefused` and every other refusal reach the caller as
        # they are: never retried.
        raise
    return after_sign_in()
