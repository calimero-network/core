"""
`Client.open_app`: a person opens an app from a deployment and lands in an
instance, with the routes and bodies core's node takes (`GET /apps?package=`,
`register/*`, `POST /apps`). Runs on the stand-in native client of
test_openapi_client.py: no node. Synthetic data only.
"""

import pytest

from calimero_client_py import (
    AdmissionRequired,
    CloudError,
    InstancesFull,
    LoginRequired,
    PasskeyCancelled,
    PasskeySiteRefused,
    with_workspace,
    workspace_from_path,
    workspace_switch_url,
)
from calimero_client_py.sealed import error_from

from test_openapi_client import Native, answer, challenge_details, client_on, refusal

PKG = "com.example.notes"
DEPLOYMENT = "dep-1"
SESSION = {
    "accountId": "acc-1",
    "sessionToken": "tok",
    "expiresAt": 9e9,
    "refreshToken": "r",
}
APPS = f"/apps?package={PKG}"


def app(app_id, org=None):
    return {
        "appId": app_id,
        "name": f"notes {app_id}",
        "owner": "acc-1",
        "org": org or f"org-{app_id}",
        "bundle": "b",
        "package": PKG,
        "version": "1.0.0",
        "deployment": DEPLOYMENT,
    }


class Node(Native):
    """The stand-in native client, with the session it holds."""

    def __init__(self, *answers, session=None):
        super().__init__(*answers)
        self.held = session

    def session(self):
        return self.held

    def use_session(self, session):
        super().use_session(session)
        self.held = dict(session)


class Passkey:
    """A passkey that records what it was asked."""

    def __init__(self, cancel_get=False):
        self.created = 0
        self.cancel_get = cancel_get

    def create(self, options):
        self.created += 1
        return {"attestationObject": "ao", "clientDataJson": "cd"}

    def get(self, challenge, *args):
        if self.cancel_get:
            raise PasskeyCancelled("dismissed")
        return {
            "credentialId": "cred",
            "authenticatorData": "ad",
            "clientDataJson": "cd",
            "signature": "sig",
        }


LOGIN_BEGIN = answer(200, {"challengeId": "l-1", "options": {"challenge": "AAEC"}})
REGISTER_BEGIN = answer(200, {"challengeId": "r-1", "options": {"challenge": "AAEC"}})
CONFIRM = refusal(412, "CONFIRM_REQUIRED", challenge_details())


def apps(*items, next=None):
    return answer(200, {"items": list(items), "next": next})


def sent(node):
    return [f"{r['method']} {r['path']}" for r in node.sent]


def bodies(node, path):
    return [r["body"] for r in node.sent if r["path"] == path]


def created(app_id):
    """The node's answer to `POST /apps`."""
    return answer(
        200,
        {
            "appId": app_id,
            "group": 7,
            "replicas": [1, 2, 3],
            "compute": False,
            "links": {},
        },
    )


BASE = {"deployment": DEPLOYMENT}


def test_a_known_user_with_one_instance_signs_in_and_lands_in_it():
    node = Node(LOGIN_BEGIN, answer(200, SESSION), apps(app("app-1")))
    passkey = Passkey()
    step = client_on(node).open_app(passkey, PKG, **BASE)
    assert (step.state, step.app_id, step.signed_up) == ("open", "app-1", False)
    assert step.app["name"] == "notes app-1"
    assert sent(node) == [
        "POST /auth/passkey/login/begin",
        "POST /auth/passkey/login/finish",
        f"GET {APPS}",
    ]
    assert passkey.created == 0


def test_a_new_user_signs_up_through_the_deployment_and_the_session_creates_the_instance():
    node = Node(
        LOGIN_BEGIN,
        refusal(401, "PASSKEY_UNKNOWN_HERE"),
        REGISTER_BEGIN,
        CONFIRM,
        answer(200, SESSION),
        apps(),
        created("app-new"),
        apps(app("app-new")),
    )
    step = client_on(node).open_app(
        Passkey(),
        PKG,
        name="Ana",
        install={"name": "Notes", "new_org": {"name": "Notes · Ana"}},
        **BASE,
    )
    assert (step.state, step.app_id, step.signed_up) == ("open", "app-new", True)
    assert step.app["name"] == "notes app-new"
    assert sent(node) == [
        "POST /auth/passkey/login/begin",
        "POST /auth/passkey/login/finish",
        "POST /auth/passkey/register/begin",
        "POST /auth/passkey/register/finish",
        "POST /auth/passkey/register/finish",
        f"GET {APPS}",
        "POST /apps",
        f"GET {APPS}",
    ]
    # The sign-up names the deployment it came through, on both halves.
    assert bodies(node, "/auth/passkey/register/begin") == [
        {"name": "Ana", "deployment": DEPLOYMENT}
    ]
    assert bodies(node, "/auth/passkey/register/finish")[0] == {
        "challengeId": "r-1",
        "registration": {"attestationObject": "ao", "clientDataJson": "cd"},
        "deployment": DEPLOYMENT,
    }
    assert bodies(node, "/apps") == [
        {
            "package": PKG,
            "deployment": DEPLOYMENT,
            "name": "Notes",
            "newOrg": {"name": "Notes · Ana"},
        }
    ]


def test_never_goes_through_the_consent_page():
    node = Node(apps(), created("app-new"), apps(app("app-new")), session=SESSION)
    step = client_on(node).open_app(Passkey(), PKG, **BASE)
    assert (step.state, step.app_id, step.signed_up) == ("open", "app-new", False)
    assert bodies(node, "/apps") == [
        {"package": PKG, "deployment": DEPLOYMENT, "name": PKG, "newOrg": {"name": PKG}}
    ]
    assert not any("/consent/" in p for p in sent(node))


def test_org_required_asks_again_with_a_new_organization():
    node = Node(
        apps(),
        refusal(400, "ORG_REQUIRED"),
        created("app-new"),
        apps(app("app-new")),
        session=SESSION,
    )
    step = client_on(node).open_app(
        Passkey(), PKG, install={"name": "Notes", "new_org": None}, **BASE
    )
    assert (step.state, step.app_id) == ("open", "app-new")
    assert bodies(node, "/apps") == [
        {"package": PKG, "deployment": DEPLOYMENT, "name": "Notes"},
        {
            "package": PKG,
            "deployment": DEPLOYMENT,
            "name": "Notes",
            "newOrg": {"name": "Notes"},
        },
    ]


def test_standalone_instance_asks_again_naming_no_organization():
    node = Node(
        apps(),
        refusal(400, "STANDALONE_INSTANCE"),
        created("app-new"),
        apps(app("app-new")),
        session=SESSION,
    )
    step = client_on(node).open_app(
        Passkey(), PKG, install={"name": "Notes", "org": "org-team"}, **BASE
    )
    assert (step.state, step.app_id) == ("open", "app-new")
    assert bodies(node, "/apps") == [
        {"package": PKG, "deployment": DEPLOYMENT, "name": "Notes", "org": "org-team"},
        {
            "package": PKG,
            "deployment": DEPLOYMENT,
            "name": "Notes",
            "newOrg": {"name": "Notes"},
        },
    ]


def test_org_instance_asks_again_without_a_new_organization():
    node = Node(
        apps(),
        refusal(400, "ORG_INSTANCE"),
        created("app-new"),
        apps(app("app-new")),
        session=SESSION,
    )
    step = client_on(node).open_app(Passkey(), PKG, **BASE)
    assert (step.state, step.app_id) == ("open", "app-new")
    assert bodies(node, "/apps") == [
        {
            "package": PKG,
            "deployment": DEPLOYMENT,
            "name": PKG,
            "newOrg": {"name": PKG},
        },
        {"package": PKG, "deployment": DEPLOYMENT, "name": PKG},
    ]


def test_another_refusal_of_the_create_reaches_the_caller_sent_once():
    node = Node(apps(), refusal(400, "NOT_OFFERED"), session=SESSION)
    with pytest.raises(CloudError) as raised:
        client_on(node).open_app(Passkey(), PKG, **BASE)
    assert raised.value.args[1:3] == (400, "NOT_OFFERED")
    assert sent(node).count("POST /apps") == 1


def test_admission_required_then_retry_finishes_the_same_sign_up():
    node = Node(
        REGISTER_BEGIN,
        refusal(403, "ADMISSION_REQUIRED", {"gate": "captcha"}),
        CONFIRM,
        answer(200, SESSION),
        apps(app("app-1")),
    )
    passkey = Passkey()
    step = client_on(node).open_app(passkey, PKG, start="sign_up", **BASE)
    assert step.state == "needs_admission"
    assert isinstance(step.error, AdmissionRequired)
    assert step.registration == {"attestationObject": "ao", "clientDataJson": "cd"}

    done = step.retry("adm-1")
    assert (done.state, done.app_id, done.signed_up) == ("open", "app-1", True)
    # One passkey made; the retry finishes its challenge with the admission.
    assert passkey.created == 1
    finishes = bodies(node, "/auth/passkey/register/finish")
    assert [
        (b["challengeId"], b.get("admission"), "confirm" in b) for b in finishes
    ] == [
        ("r-1", None, False),
        ("r-1", "adm-1", False),
        ("r-1", "adm-1", True),
    ]
    assert sent(node).count("POST /auth/passkey/register/begin") == 1


def test_instances_full_answers_full_and_opens_nothing():
    node = Node(
        apps(),
        refusal(409, "INSTANCES_FULL", message="this deployment is full"),
        session=SESSION,
    )
    step = client_on(node).open_app(Passkey(), PKG, **BASE)
    assert step.state == "full"
    assert isinstance(step.error, InstancesFull)
    assert sent(node).count("POST /apps") == 1


def test_several_instances_offer_a_pick_and_a_kept_workspace_opens_without_one():
    # Two pages: the second is behind the first's `next`.
    node = Node(
        apps(app("app-1", "org-mine"), next="c-2"),
        apps(app("app-2", "org-team")),
        session=SESSION,
    )
    step = client_on(node).open_app(Passkey(), PKG, **BASE)
    assert sent(node) == [f"GET {APPS}", f"GET {APPS}&cursor=c-2"]
    assert step.state == "pick"
    assert [(a["appId"], a["org"]) for a in step.apps] == [
        ("app-1", "org-mine"),
        ("app-2", "org-team"),
    ]
    chosen = step.choose("app-2")
    assert (chosen.state, chosen.app_id) == ("open", "app-2")
    with pytest.raises(ValueError, match="not one of"):
        step.choose("app-9")

    again = Node(apps(app("app-1"), app("app-2")), session=SESSION)
    kept = client_on(again).open_app(Passkey(), PKG, workspace="app-2", **BASE)
    assert (kept.state, kept.app_id) == ("open", "app-2")


def test_a_passkey_held_to_another_site_is_raised_and_never_retried():
    node = Node(
        LOGIN_BEGIN,
        refusal(
            401,
            "UNAUTHENTICATED",
            message="this passkey was registered for another site",
        ),
    )
    passkey = Passkey()
    with pytest.raises(PasskeySiteRefused) as raised:
        client_on(node).open_app(passkey, PKG, **BASE)
    assert not isinstance(raised.value, LoginRequired)
    assert sent(node) == [
        "POST /auth/passkey/login/begin",
        "POST /auth/passkey/login/finish",
    ]
    assert passkey.created == 0


def test_a_site_refusal_of_the_create_is_raised_once():
    node = Node(
        apps(),
        refusal(
            403,
            "ASSERTION_REFUSED",
            message="this passkey was registered for another site",
        ),
        session=SESSION,
    )
    with pytest.raises(PasskeySiteRefused) as raised:
        client_on(node).open_app(Passkey(), PKG, **BASE)
    assert raised.value.args[1:3] == (403, "ASSERTION_REFUSED")
    assert sent(node).count("POST /apps") == 1


def test_without_a_deployment_the_sign_up_sends_what_it_always_did():
    node = Node(REGISTER_BEGIN, CONFIRM, answer(200, SESSION), apps())
    step = client_on(node).open_app(
        Passkey(),
        PKG,
        deployment=None,
        start="sign_up",
        name="Ana",
    )
    assert step.state == "no_deployment"
    assert bodies(node, "/auth/passkey/register/begin") == [{"name": "Ana"}]
    finish = bodies(node, "/auth/passkey/register/finish")[0]
    assert sorted(finish) == ["challengeId", "registration"]
    assert "POST /apps" not in sent(node)

    # `sign_up` itself, without a deployment: unchanged.
    plain = Node(REGISTER_BEGIN, CONFIRM, answer(200, SESSION))
    client_on(plain).sign_up(Passkey(), "Ana", invite="inv-1")
    assert bodies(plain, "/auth/passkey/register/begin") == [
        {"name": "Ana", "invite": "inv-1"}
    ]
    assert sorted(bodies(plain, "/auth/passkey/register/finish")[0]) == [
        "challengeId",
        "invite",
        "registration",
    ]


def test_a_dismissed_passkey_prompt_is_cancelled_not_a_sign_up():
    node = Node(LOGIN_BEGIN)
    step = client_on(node).open_app(Passkey(cancel_get=True), PKG, **BASE)
    assert (step.state, step.step) == ("cancelled", "sign_in")
    assert "POST /auth/passkey/register/begin" not in sent(node)


def test_workspaces_name_each_organization_the_session_reads():
    node = Node(
        apps(app("app-1", "org-mine"), next="c-2"),
        apps(app("app-2", "org-team")),
        answer(200, {"orgId": "org-mine", "name": "Notes · Ana"}),
        refusal(403, "FORBIDDEN"),
        session=SESSION,
    )
    found = client_on(node).workspaces(PKG, org_names=True)
    assert [(w.app_id, w.name, w.org, w.org_name) for w in found] == [
        ("app-1", "notes app-1", "org-mine", "Notes · Ana"),
        ("app-2", "notes app-2", "org-team", None),
    ]
    assert sent(node)[2:] == [
        "GET /orgs/org-mine?limit=1",
        "GET /orgs/org-team?limit=1",
    ]


def test_workspace_paths():
    assert workspace_from_path("/1.0.0/w/app-1") == "app-1"
    assert workspace_from_path("/1.0.0/w/app-1/notes/3") == "app-1"
    assert workspace_from_path("/1.0.0/") is None
    assert with_workspace("/1.0.0/", "app-1") == "/1.0.0/w/app-1"
    assert with_workspace("/1.0.0/w/app-1", "app-2") == "/1.0.0/w/app-2"
    assert with_workspace("/", "a b") == "/w/a%20b"
    assert workspace_switch_url("app-2") == "/app/app-2/w/app-2"
    assert (
        workspace_switch_url("app-2", DEPLOYMENT)
        == "/app/app-2/w/app-2?deployment=dep-1"
    )


def _error(status, code, message):
    import json

    return error_from(
        status,
        json.dumps({"status": status, "error": code, "message": message}).encode(),
    )


def test_error_from_types_the_site_refusal_admissions_and_a_full_deployment():
    site = "this passkey was registered for another site"
    assert isinstance(_error(403, "ASSERTION_REFUSED", site), PasskeySiteRefused)
    other = _error(403, "ASSERTION_REFUSED", "signature mismatch")
    assert type(other) is CloudError
    assert isinstance(_error(401, "UNAUTHENTICATED", site), PasskeySiteRefused)
    assert isinstance(_error(401, "UNAUTHENTICATED", "expired"), LoginRequired)
    assert isinstance(_error(403, "ADMISSION_REQUIRED", ""), AdmissionRequired)
    assert isinstance(_error(409, "INSTANCES_FULL", ""), InstancesFull)
