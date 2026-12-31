//! Joint accounts on a cluster, through the HTTP API with a passkey per person
//! ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).

use calimero_client::transport::Request;
use calimero_client::types::{TeamJoin, ViewsRequestConsistency};
use calimero_client::{Client, Error};
use calimero_identity::recovery::recovery_public;
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::proof::{Consent, Statement};
use calimero_node::system::joint::{approve_args, JOINT_ACTION_TTL_SECS};
use calimero_node::system::SystemCmd;
use calimero_node::types::caps;
use reqwest::Method;
use serde_json::{json, Value};

use crate::builds::{self, given_back, restore, rows_on, At};
use crate::common::egress::{join, post};
use crate::common::{self, signed_up, typed, wire, Cluster};
use crate::component_cluster::{mpk_bound, mpk_using};
use crate::harness::poll::{found, until, EVENTUALLY};
use crate::restore::collect;

const PACKAGE: &str = "com.test.joint";
const V1: &str = "0.1.0";
const V2: &str = "0.1.1";
/// What [`V2`] adds in a red update.
const TELEMETRY: &str = "https://telemetry.example/";
/// Longer than members have to approve an action.
const PAST_EXPIRY_MS: i64 = 7 * 24 * 3600 * 1000 + 60_000;

struct Person {
    client: Client,
    pk: SoftAuthenticator,
    id: String,
}

impl Person {
    async fn new(c: &Cluster, node: usize, name: &str) -> Self {
        let (client, pk) = signed_up(c, node, name).await;
        let id = s(&wire(client.auth().me().await.unwrap())["accountId"]);
        Self { client, pk, id }
    }

    /// Signs in afresh, as after a session ended.
    async fn sign_in(&mut self, c: &Cluster, node: usize) {
        self.client = c.client(node);
        let _s = self.client.sign_in(&mut self.pk).await.unwrap();
    }

    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn post(&mut self, path: &str, body: Value) -> Result<Value, Error> {
        post(&self.client, &mut self.pk, path, body).await
    }

    async fn get(&self, path: &str) -> Value {
        let req = Request::new(Method::GET, path.to_owned());
        self.client.transport().json(req).await.unwrap()
    }
}

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

/// A cluster, its people, and alice's organization with two apps on its app team. Dave and erin
/// share the joint account with her; bob is an ordinary member; carol is no member.
struct World {
    c: Cluster,
    alice: Person,
    dave: Person,
    erin: Person,
    bob: Person,
    carol: Person,
    org: String,
    app: String,
    /// A second app of the same release.
    hall: String,
    team: String,
}

impl World {
    /// The app installed as an owner does it, whose team she leads. `adds` is what [`V2`]
    /// reaches that [`V1`] does not.
    async fn installed(adds: &[&str]) -> Self {
        let c = Cluster::start(3).await;
        let mut alice = Person::new(&c, 0, "alice").await;
        let dave = Person::new(&c, 1, "dave").await;
        let erin = Person::new(&c, 2, "erin").await;
        let bob = Person::new(&c, 1, "bob").await;
        let carol = Person::new(&c, 2, "carol").await;
        let made = alice.client.orgs().create("Acme", None, None).await;
        let org = s(&wire(made.unwrap())["orgId"]);
        for who in [&dave, &erin, &bob] {
            join(&alice.client, &mut alice.pk, &org, "member", &who.client).await;
        }
        let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
        let wasm = common::component_without_public_views("fixture-files");
        for (version, outbound) in [(V1, &[][..]), (V2, adds)] {
            let none = (None, None);
            let code = (&wasm[..], None);
            let mpk = mpk_bound(
                PACKAGE,
                version,
                code,
                &key,
                outbound,
                None,
                Value::Null,
                none,
            );
            let _ok = (alice.client.packages().upload(mpk, Some(&org)).await).unwrap();
        }
        let mut apps = Vec::new();
        for name in ["room", "hall"] {
            let body = json!({ "name": name, "org": org, "package": PACKAGE, "version": V1 });
            let made = alice.client.apps().create(typed(body)).await.unwrap();
            apps.push(s(&wire(made)["appId"]));
        }
        let [app, hall]: [String; 2] = apps.try_into().unwrap();
        let scoped = (alice.client.orgs())
            .app_teams_scope(&org, None, None, Some(&mut alice.pk))
            .await;
        let _ok = scoped.unwrap();
        let listed = alice.client.orgs().app_team_list(&org, None, None).await;
        let team = s(&wire(listed.unwrap())["items"][0]["teamId"]);
        let mut w = Self {
            c,
            alice,
            dave,
            erin,
            bob,
            carol,
            org,
            app,
            hall,
            team,
        };
        for id in w.member_ids().into_iter().filter(|id| *id != w.alice.id) {
            let added = (w.alice.client.orgs())
                .team_set_member(
                    &w.org,
                    &w.team,
                    typed(json!({ "account": id })),
                    Some(&mut w.alice.pk),
                )
                .await;
            let _ok = added.unwrap();
        }
        w
    }

    async fn allow_joint(&self, allowed: bool) {
        let ops = self.c.client(0);
        ops.use_api_key("ops-secret").await;
        let sign = Some(&common::operator_sign as &calimero_client::OperatorSigner);
        let _ok = ops.ops().joint_accounts_set(allowed, sign).await.unwrap();
    }

    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn new_joint(&mut self, members: &[&str]) -> Result<String, Error> {
        let body = json!({ "name": "A, D and E", "members": members, "threshold": 2 });
        let made = self.alice.post("joint-accounts", body).await?;
        Ok(s(&made["accountId"]))
    }

    /// The account of alice, dave and erin that acts with two of them, accepted.
    async fn joint(&mut self) -> String {
        self.allow_joint(true).await;
        let ids = [&self.alice, &self.dave, &self.erin].map(|p| p.id.clone());
        let members = ids.each_ref().map(String::as_str);
        let joint = self.new_joint(&members).await.unwrap();
        let accept = format!("joint-accounts/{joint}/accept");
        for who in [&mut self.dave, &mut self.erin] {
            let _ok = who.post(&accept, json!({})).await.unwrap();
        }
        joint
    }

    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn caps(
        &mut self,
        bits: u32,
        account: Option<&str>,
        team: Option<&str>,
    ) -> Result<(), Error> {
        let set = (self.alice.client.orgs())
            .capabilities(
                &self.org,
                u64::from(bits),
                account,
                team,
                Some(&mut self.alice.pk),
            )
            .await;
        set.map(|_| ())
    }

    /// Clears the defaults and every row's capabilities.
    async fn clear_caps(&mut self) {
        self.clear_rows().await;
        let team = self.team.clone();
        self.caps(0, None, None).await.unwrap();
        self.caps(0, None, Some(&team)).await.unwrap();
    }

    /// Clears every member's rows; a row copied from a default keeps its bits without this.
    async fn clear_rows(&mut self) {
        let team = self.team.clone();
        for id in self.member_ids() {
            self.caps(0, Some(&id), None).await.unwrap();
            self.caps(0, Some(&id), Some(&team)).await.unwrap();
        }
    }

    /// The organization's members, alice among them.
    fn member_ids(&self) -> Vec<String> {
        let all = [&self.alice, &self.dave, &self.erin, &self.bob];
        all.map(|p| p.id.clone()).into()
    }

    /// A transfer of each app by `joint` to each member: the route and its body.
    fn transfers(&self, joint: &str) -> Vec<(String, Value)> {
        let mut all = Vec::new();
        for app in [&self.app, &self.hall] {
            for to in self.member_ids() {
                let body = json!({ "to": to, "jointAccount": joint });
                all.push((format!("apps/{app}/transfer"), body));
            }
        }
        all
    }

    async fn revoke_invites(&mut self) {
        let listed = self.alice.client.orgs().invite_list(&self.org, None, None);
        let listed = wire(listed.await.unwrap());
        for invite in listed["items"].as_array().unwrap() {
            let key = s(&invite["inviteKey"]);
            let revoked = (self.alice.client.orgs())
                .invite_revoke(&self.org, &key, Some(&mut self.alice.pk))
                .await;
            let _ok = revoked.unwrap();
        }
    }

    async fn role(&mut self, account: &str, role: &str) {
        let path = format!("orgs/{}/members", self.org);
        let body = json!({ "account": account, "role": role });
        let _ok = self.alice.post(&path, body).await.unwrap();
    }

    async fn give_up_lead(&mut self) {
        let body = typed(json!({ "account": self.alice.id, "lead": false }));
        let set = (self.alice.client.orgs())
            .team_set_member(&self.org, &self.team, body, Some(&mut self.alice.pk))
            .await;
        let _ok = set.unwrap();
    }

    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn hand_over(&mut self, joint: &str) -> Result<Value, Error> {
        let path = format!("orgs/{}/members", self.org);
        let body = json!({ "account": joint, "role": "owner" });
        self.alice.post(&path, body).await
    }

    async fn transfer_to(&mut self, joint: &str) {
        for app in [&self.app, &self.hall] {
            let path = format!("apps/{app}/transfer");
            let _ok = self
                .alice
                .post(&path, json!({ "to": joint }))
                .await
                .unwrap();
        }
    }

    /// Hands the organization and the app to the joint account, in the documented order.
    async fn hand_to(&mut self, joint: &str) {
        self.clear_caps().await;
        self.revoke_invites().await;
        self.give_up_lead().await;
        let _ok = self.hand_over(joint).await.unwrap();
        self.transfer_to(joint).await;
    }

    /// [`Self::installed`], then handed to a joint account.
    async fn jointly_owned() -> (Self, String) {
        let mut w = Self::installed(&[]).await;
        let joint = w.joint().await;
        w.hand_to(&joint).await;
        (w, joint)
    }

    async fn record(&self) -> Value {
        wire(self.bob.client.apps().get(&self.app).await.unwrap())
    }

    /// Who owns the app and which release it runs.
    async fn owner_and_version(&self) -> (String, String) {
        let r = self.record().await;
        (s(&r["owner"]), s(&r["release"]["version"]))
    }

    /// The app's owner, access and release, and the organization's members and teams.
    async fn rows(&self) -> Value {
        let orgs = self.bob.client.orgs();
        let r = self.record().await;
        let o = wire(orgs.get(&self.org, None, None).await.unwrap());
        let t = wire(orgs.team_get(&self.org, &self.team).await.unwrap());
        json!([
            r["owner"],
            r["grants"],
            r["release"],
            o["members"],
            o["teams"],
            t
        ])
    }

    /// The actions of `joint` its member `dave` is shown.
    async fn actions(&self, joint: &str) -> Vec<Value> {
        let listed = self.dave.get("joint-accounts").await;
        let mut accounts = listed["items"].as_array().unwrap().iter();
        let account = accounts.find(|a| a["accountId"] == joint);
        let account = account.unwrap_or_else(|| panic!("no joint account in {listed}"));
        account["actions"].as_array().unwrap().clone()
    }
}

/// `answer` is `409 JOINT_APPROVALS_NEEDED`, approved by `by` alone, one short of two.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
fn one_of_two(answer: Result<Value, Error>, by: &str) {
    let e = answer.expect_err("carried out on one approval");
    assert_eq!(e.code(), Some("JOINT_APPROVALS_NEEDED"), "{e}");
    let details = e.details().unwrap();
    assert_eq!(details["approvedBy"], json!([by]), "{e}");
    assert_eq!(details["needed"], json!(1), "{e}");
}

#[track_caller]
fn refused<T: std::fmt::Debug>(answer: Result<T, Error>, code: &str, what: &str) {
    let e = answer.expect_err(what);
    assert_eq!(e.code(), Some(code), "{what}: {e}");
}

/// `answer` refuses for want of the right, saying `why`; a status and code alone would also
/// pass on a malformed request.
#[track_caller]
fn denied<T: std::fmt::Debug>(answer: Result<T, Error>, why: &str, what: &str) {
    let e = answer.expect_err(what).to_string();
    assert!(e.contains(why), "{what}: {e}");
}

/// Joint accounts are made only while the operator's setting is on, and ones already made
/// still work with it off. The owner of an ordinary setup hands its organization over only once
/// nobody else has a way into it, and afterwards nobody changes anything of the app alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_goes_to_a_joint_account_only_once_nobody_else_has_a_way_into_it() {
    let mut w = World::installed(&[]).await;
    let everyone = [w.alice.id.clone(), w.dave.id.clone()];
    let pair = [everyone[0].as_str(), everyone[1].as_str()];
    refused(w.new_joint(&pair).await, "JOINT_ACCOUNTS_OFF", "never on");
    let joint = w.joint().await;
    let waiting = w.new_joint(&pair).await.unwrap();
    w.allow_joint(false).await;
    refused(w.new_joint(&pair).await, "JOINT_ACCOUNTS_OFF", "off again");
    let early = w.hand_over(&waiting).await;
    denied(early, "every member", "handed over before dave accepted");
    let accept = format!("joint-accounts/{waiting}/accept");
    let _ok = w.dave.post(&accept, json!({})).await.unwrap();
    let listed = w.dave.get("joint-accounts").await;
    let listed = listed["items"].as_array().unwrap().iter();
    let listed = listed.filter(|a| a["accountId"] == waiting.as_str());
    let accepted: Vec<bool> = listed
        .flat_map(|a| a["members"].as_array().unwrap())
        .map(|m| m["accepted"] == true)
        .collect();
    assert_eq!(accepted, [true, true], "accepted while off");

    let ci = w.c.client(1);
    let for_ci = typed(json!({ "label": "ci", "upgrades": { "app": w.app } }));
    let key = (w.alice.client.auth()).apikey_create(for_ci, Some(&mut w.alice.pk));
    ci.use_api_key(&key.await.unwrap().key).await;

    // Every kind of way in, on top of the app team the owner leads and its default.
    let (org, app, team) = (w.org.clone(), w.app.clone(), w.team.clone());
    let (dave_id, bob_id) = (w.dave.id.clone(), w.bob.id.clone());
    w.role(&dave_id, "admin").await;
    w.caps(caps::MANAGE_PACKAGE, Some(&bob_id), None)
        .await
        .unwrap();
    w.caps(caps::DELETE_TEAM, Some(&bob_id), Some(&team))
        .await
        .unwrap();
    let public = recovery_public(&[7; 32]);
    let set = (w.alice.client.orgs())
        .recovery_set(&org, Some(Some(&public)), Some(&mut w.alice.pk))
        .await;
    let _ok = set.unwrap();
    let made = (w.alice.client.orgs())
        .invite_create(
            &org,
            typed(json!({ "role": "member" })),
            Some(&mut w.alice.pk),
        )
        .await;
    let _pending = made.unwrap();

    let admins = "its other admins";
    let recovery = "its recovery key";
    let invites = "its pending invites";
    let leads = format!("the leads of its teams (team {team})");
    let (held, row, default) = ("MANAGE_PACKAGE", "DELETE_TEAM", "CREATE_CHILD_TEAM");
    let all = [admins, recovery, invites, &leads, held, row, default];
    let mut left = all.to_vec();
    for step in 0..=all.len() + 1 {
        let gone = match step {
            0 => None,
            1 => {
                w.caps(0, Some(&bob_id), None).await.unwrap();
                Some(held)
            }
            2 => {
                w.caps(0, Some(&bob_id), Some(&team)).await.unwrap();
                Some(row)
            }
            3 => {
                // The team's default alone still refuses it.
                w.clear_rows().await;
                None
            }
            4 => {
                w.clear_caps().await;
                Some(default)
            }
            5 => {
                w.revoke_invites().await;
                Some(invites)
            }
            6 => {
                w.role(&dave_id, "member").await;
                Some(admins)
            }
            7 => {
                let cleared = (w.alice.client.orgs())
                    .recovery_set(&org, Some(None), Some(&mut w.alice.pk))
                    .await;
                let _ok = cleared.unwrap();
                Some(recovery)
            }
            _ => break,
        };
        left.retain(|x| Some(*x) != gone);
        let e = w.hand_over(&joint).await.expect_err("a way in is left");
        let e = e.to_string();
        assert!(e.contains("no other way in"), "{step}: {e}");
        for way in all {
            assert_eq!(e.contains(way), left.contains(&way), "{step} {way}: {e}");
        }
    }
    assert_eq!(left, [leads.as_str()]);
    w.give_up_lead().await;
    let _ok = w.hand_over(&joint).await.unwrap();
    w.transfer_to(&joint).await;

    // The app still works for the team.
    let put = (w.bob.client)
        .call_with_body(&app, "putBody", &json!({}), None, common::stream(1000, 3))
        .await
        .unwrap();
    assert!(put.result.is_string(), "{:?}", put.result);

    let before = w.rows().await;
    assert_eq!(before[0], json!(joint), "{before}");
    assert!(!before[1].is_null(), "{before}");
    let carol_id = w.carol.id.clone();
    let hidden = "404 NOT_FOUND: no such app";
    let no_org = "404 NOT_FOUND: no such organization";
    for (name, who, outsider) in [
        ("the former owner", &mut w.alice, false),
        ("a member", &mut w.bob, false),
        ("a stranger", &mut w.carol, true),
    ] {
        // What a stranger is not shown answers as if it were missing.
        let why = |member: &'static str, stranger: &'static str| {
            if outsider {
                stranger
            } else {
                member
            }
        };
        let what = |act: &str| format!("{name}: {act}");
        let upgrade = format!("apps/{app}/upgrade");
        let got = who.post(&upgrade, json!({ "version": V2 })).await;
        let no = why("approves its upgrades", hidden);
        denied(got, no, &what("upgrade"));
        let to = json!({ "to": who.id });
        let got = who.post(&format!("apps/{app}/transfer"), to).await;
        let no = why("may transfer it", hidden);
        denied(got, no, &what("transfer"));
        let dir = tempfile::tempdir().unwrap();
        let pk = &mut who.pk as &mut dyn calimero_client::Passkey;
        let got = who.client.export_app(&app, dir.path(), Some(pk)).await;
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        denied(got, why("exports it whole", hidden), &what("export"));
        let opened = typed(json!([{ "kind": "org" }]));
        let got = who.client.apps().access(&app, opened).await;
        let no = why("may change its access", hidden);
        denied(got, no, &what("access"));
        let added = typed(json!({ "account": carol_id }));
        let got = (who.client.orgs())
            .team_set_member(&org, &team, added, Some(&mut who.pk))
            .await;
        denied(got, "not allowed to manage this team", &what("team member"));
        let invited = typed(json!({ "role": "member" }));
        let got = (who.client.orgs())
            .invite_create(&org, invited, Some(&mut who.pk))
            .await;
        let no = why("needs the INVITE_MEMBERS capability", "not a member");
        denied(got, no, &what("invite"));
        for parent in [None, Some(team.as_str())] {
            let got = (who.client.orgs())
                .team_create(&org, "mine", TeamJoin::Invite, parent)
                .await;
            let no = why("not allowed to create this team", no_org);
            denied(got, no, &what("new team"));
        }
        let got = (who.client.apps())
            .public_link_create(&app, None, None, None, None, Some(&mut who.pk))
            .await;
        let no = why("makes its public links", hidden);
        denied(got, no, &what("public link"));
    }
    let alone = json!({ "version": V2 });
    let together = json!({ "version": V2, "jointAccount": joint });
    for body in [alone, together] {
        let kept = Request::new(Method::POST, format!("apps/{app}/upgrade")).json(body);
        let got = ci.transport().json(kept).await;
        refused(got, "FORBIDDEN", "the former owner's upgrade key");
    }
    assert_eq!(w.rows().await, before);

    // The account made while the setting was on still approves and acts with it off.
    let out = json!({ "to": dave_id, "jointAccount": joint });
    let transfer = format!("apps/{app}/transfer");
    one_of_two(w.alice.post(&transfer, out.clone()).await, &w.alice.id);
    let _ok = w.dave.post(&transfer, out).await.unwrap();
    assert_eq!(w.owner_and_version().await.0, dave_id);
}

/// Any two of the three members upgrade and transfer, and one alone does neither. An approval
/// counts for one action on one app, once, within its week, until its giver takes it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn any_two_of_three_members_act_and_an_approval_counts_for_one_action_until_it_expires() {
    let (mut w, joint) = World::jointly_owned().await;
    let app = w.app.clone();
    let (alice, dave, erin) = (w.alice.id.clone(), w.dave.id.clone(), w.erin.id.clone());
    let upgrade = format!("apps/{app}/upgrade");
    let transfer = format!("apps/{app}/transfer");
    let withdraw = format!("joint-accounts/{joint}/withdraw");
    let joined = json!(joint);

    let next = json!({ "version": V2, "jointAccount": joint });
    for _ in 0..2 {
        one_of_two(w.erin.post(&upgrade, next.clone()).await, &erin);
    }
    let other = w.bob.post(&upgrade, next.clone()).await;
    refused(other, "NOT_FOUND", "not a member of the joint account");
    let waits = w.actions(&joint).await;
    assert_eq!(waits[0]["method"], "__upgrade", "{waits:?}");
    assert_eq!(waits[0]["approvedBy"], json!([erin]), "{waits:?}");
    assert_eq!(waits[0]["release"]["version"], V2, "{waits:?}");
    assert_eq!(w.owner_and_version().await, (joint.clone(), V1.to_owned()));
    let done = w.alice.post(&upgrade, next).await.unwrap();
    assert_eq!(done["status"], json!("ok"), "{done}");
    assert_eq!(w.owner_and_version().await, (joint.clone(), V2.to_owned()));
    assert_eq!(w.actions(&joint).await, Vec::<Value>::new(), "done");

    // Every pair acts: erin and alice above, then alice and dave, then dave and erin.
    // The same transfer twice takes two approvals twice.
    let out = json!({ "to": dave, "jointAccount": joint });
    one_of_two(w.alice.post(&transfer, out.clone()).await, &alice);
    let _ok = w.dave.post(&transfer, out.clone()).await.unwrap();
    assert_eq!(w.owner_and_version().await.0, dave);
    let _ok = (w.dave.post(&transfer, json!({ "to": joined })).await).unwrap();
    one_of_two(w.dave.post(&transfer, out.clone()).await, &dave);
    assert_eq!(w.owner_and_version().await.0, joint, "a used approval");
    let _ok = w.erin.post(&transfer, out.clone()).await.unwrap();
    assert_eq!(w.owner_and_version().await.0, dave);
    let _ok = (w.dave.post(&transfer, json!({ "to": joined })).await).unwrap();

    // Alice's approval of a transfer to dave is none of one to erin, nor of another app's.
    let hand = format!("apps/{}/transfer", w.hall);
    one_of_two(w.alice.post(&transfer, out.clone()).await, &alice);
    let elsewhere = json!({ "to": erin, "jointAccount": joint });
    one_of_two(w.dave.post(&transfer, elsewhere).await, &dave);
    one_of_two(w.erin.post(&hand, out.clone()).await, &erin);
    assert_eq!(w.owner_and_version().await.0, joint);
    // Three wait, each on the one member who asked; done ones may stay listed.
    let mut waiting = w.actions(&joint).await;
    waiting.retain(|a| a["approvedBy"].as_array().unwrap().len() == 1);
    assert_eq!(waiting.len(), 3, "{waiting:?}");

    // Taking it back: only one's own, and the action goes with its last approval.
    let listed = w.actions(&joint).await.len();
    let ours = waiting.iter().find(|a| a["approvedBy"] == json!([alice]));
    let id = s(&ours.unwrap()["id"]);
    let not_given = w.erin.post(&withdraw, json!({ "action": id })).await;
    refused(not_given, "NOT_FOUND", "withdrew another's approval");
    let _ok = (w.alice.post(&withdraw, json!({ "action": id })).await).unwrap();
    let ids = w.actions(&joint).await;
    assert_eq!(ids.len(), listed - 1, "{ids:?}");
    assert!(ids.iter().all(|a| a["id"] != id.as_str()), "{ids:?}");
    let again = w.alice.post(&withdraw, json!({ "action": id })).await;
    refused(again, "NOT_FOUND", "withdrew twice");
    one_of_two(w.erin.post(&transfer, out.clone()).await, &erin);
    assert_eq!(w.owner_and_version().await.0, joint, "a withdrawn approval");

    // A week later the approvals are gone: the second member starts over.
    w.c.advance_all(PAST_EXPIRY_MS);
    w.dave.sign_in(&w.c, 1).await;
    w.bob.sign_in(&w.c, 1).await;
    assert_eq!(w.actions(&joint).await, Vec::<Value>::new());
    one_of_two(w.dave.post(&transfer, out.clone()).await, &dave);
    assert_eq!(w.owner_and_version().await.0, joint);
}

/// A member who proposes until refused leaves room for the others, and the account acts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_members_proposals_never_stop_the_others_from_acting() {
    let (mut w, joint) = World::jointly_owned().await;
    let proposals = w.transfers(&joint);
    // Alice's share of the list is 6 of 20.
    let mut proposed = 0;
    let full = loop {
        let next = proposals.get(proposed).expect("never refused");
        let (path, body) = next.clone();
        match w.alice.post(&path, body).await {
            Err(e) if e.code() == Some("JOINT_APPROVALS_NEEDED") => proposed += 1,
            other => break other.expect_err("carried out alone"),
        }
    };
    assert_eq!(
        common::code(&full),
        (429, "QUOTA_EXCEEDED".to_owned()),
        "{full}"
    );
    assert_eq!(proposed, 6);
    let (path, body) = proposals[proposed].clone();
    one_of_two(w.erin.post(&path, body.clone()).await, &w.erin.id);
    let _ok = w.dave.post(&path, body.clone()).await.unwrap();
    let app = path.split('/').nth(1).unwrap();
    let got = wire(w.bob.client.apps().get(app).await.unwrap());
    assert_eq!(got["owner"], body["to"], "{got}");
}

/// Under a policy that asks for a second approver, the ordinary owner waits for another person
/// before a red update; a joint account's members are that second approver.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_red_update_of_a_joint_accounts_app_needs_only_its_members_approvals() {
    let mut w = World::installed(&[TELEMETRY]).await;
    let (org, app) = (w.org.clone(), w.app.clone());
    let policy = Request::new(Method::POST, format!("orgs/{org}/upgrade-policy"))
        .json(json!({ "policy": { "secondApprover": true } }));
    let set = w
        .alice
        .client
        .transport()
        .confirmed(policy, &mut w.alice.pk);
    let _ok = set.await.unwrap();
    let upgrade = format!("apps/{app}/upgrade");
    let alone = w.alice.post(&upgrade, json!({ "version": V2 })).await;
    refused(alone, "SECOND_APPROVAL_REQUIRED", "the owner alone");

    let joint = w.joint().await;
    w.hand_to(&joint).await;
    let update = w.dave.get(&format!("apps/{app}/update")).await;
    assert_eq!(update["available"]["class"], "red", "{update}");
    assert_eq!(update["policy"]["secondApprover"], true, "{update}");
    let next = json!({ "version": V2, "jointAccount": joint });
    one_of_two(w.alice.post(&upgrade, next.clone()).await, &w.alice.id);
    assert_eq!(w.owner_and_version().await.1, V1);
    let done = w.dave.post(&upgrade, next).await.unwrap();
    assert_eq!(done["status"], json!("ok"), "{done}");
    assert_eq!(w.owner_and_version().await.1, V2);
}

/// The members of a joint account approve an upgrade that goes on without a restore point as such:
/// an approval of the same upgrade given without that does not count for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn members_approve_an_upgrade_without_a_restore_point_as_such() {
    let (mut w, joint) = World::jointly_owned().await;
    let upgrade = format!("apps/{}/upgrade", w.app);
    let plain = json!({ "version": V2, "jointAccount": joint });
    let mut without = plain.clone();
    without["withoutRestorePoint"] = json!(true);
    one_of_two(w.erin.post(&upgrade, plain).await, &w.erin.id);
    one_of_two(w.dave.post(&upgrade, without.clone()).await, &w.dave.id);
    let waiting = w.actions(&joint).await;
    let named = |a: &&Value| a["args"].get("withoutRestorePoint") == Some(&json!(true));
    assert_eq!(
        (waiting.len(), waiting.iter().filter(named).count()),
        (2, 1),
        "{waiting:?}"
    );
    let done = w.alice.post(&upgrade, without).await.unwrap();
    assert_eq!(done["status"], json!("ok"), "{done}");
    assert_eq!(w.owner_and_version().await.1, V2);
}

/// The operator sees which apps are of an organization a joint account owns: none is restored.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_sees_which_apps_a_joint_account_owns() {
    let mut w = World::installed(&[]).await;
    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let scope = async |app: &str| {
        let apps = wire(ops.ops().apps(None, None).await.unwrap());
        let mut items = apps["items"].as_array().unwrap().iter();
        items.find(|a| a["app"] == app).unwrap()["scope"].clone()
    };
    let alone = json!({ "kind": "org", "org": w.org });
    assert_eq!(scope(&w.app).await, alone);
    let joint = w.joint().await;
    w.hand_to(&joint).await;
    let jointly = json!({ "kind": "org", "org": w.org, "joint": true });
    assert_eq!(scope(&w.app).await, jointly);
    let own = wire(
        w.alice
            .client
            .orgs()
            .apps(&w.org, None, None)
            .await
            .unwrap(),
    );
    assert_eq!(
        own["items"][0]["scope"], alone,
        "its people see it elsewhere"
    );
}

/// No app of another organization is made that names the joint account's app as its member, not
/// even in an entry a node made up, so it holds up no upgrade the members approve.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nobody_makes_an_app_that_takes_a_joint_accounts_app_as_its_member() {
    let (mut w, joint) = World::jointly_owned().await;
    let key = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    let wasm = common::component_without_public_views("fixture-files");
    let bobs = w.bob.client.orgs().create("Bob's", None, None).await;
    let bobs = s(&wire(bobs.unwrap())["orgId"]);
    let uses = json!({ "x": { "package": "com.test.part", "range": "^0.1", "version": "0.1.0" } });
    for (package, uses) in [("com.test.part", Value::Null), ("com.test.whole", uses)] {
        // A custom section named after the package: a module belongs to one signer.
        let name = package.as_bytes();
        let len = u8::try_from(name.len()).unwrap();
        let wasm = [&wasm[..], &[0, len + 1, len], name].concat();
        let mpk = mpk_using(package, "0.1.0", &wasm, &key, &[], uses);
        let _ok = (w.bob.client.packages().upload(mpk, Some(&bobs)).await).unwrap();
    }
    let body =
        json!({ "name": "whole", "org": bobs, "package": "com.test.whole", "version": "0.1.0" });
    let made = wire(w.bob.client.apps().create(typed(body)).await.unwrap());
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    let whole = s(&made["appId"]);
    let mut forged = node.sys(|s| s.apps.records[&whole].clone());
    forged.app_id = "forgedAAAAAAAAAAAAAAAA".to_owned();
    forged.name = "forged".to_owned();
    forged.group = 0;
    forged.links = [("x".to_owned(), w.app.clone())].into();
    let org = node.org_of(&forged.org).map(Box::new);
    let forge = SystemCmd::CreateApp {
        app: Box::new(forged),
        org,
        unit_offer: None,
        join: None,
    };
    let refused = node.sys_write(&forge).await.unwrap_err().to_string();
    assert!(
        refused.contains("its own organization and owner"),
        "{refused}"
    );

    let upgrade = format!("apps/{}/upgrade", w.app);
    let next = json!({ "version": V2, "jointAccount": joint });
    one_of_two(w.alice.post(&upgrade, next.clone()).await, &w.alice.id);
    let done = w.dave.post(&upgrade, next).await.unwrap();
    assert_eq!(done["status"], json!("ok"), "{done}");
    assert_eq!(w.owner_and_version().await, (joint, V2.to_owned()));
}

/// Arguments the API never writes, in an entry a node made up around a member's own passkey,
/// leave the list readable for every member.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_action_with_malformed_arguments_leaves_the_list_readable() {
    let (mut w, joint) = World::jointly_owned().await;
    let transfer = format!("apps/{}/transfer", w.app);
    let out = json!({ "to": w.dave.id, "jointAccount": joint });
    one_of_two(w.alice.post(&transfer, out).await, &w.alice.id);
    let expires_at = w.actions(&joint).await[0]["expiresAt"].as_u64().unwrap();

    let action = Statement::new(&w.app, "__upgrade", &json!([]));
    let args = approve_args(&action, expires_at);
    let signed = Statement::new(&format!("account:{joint}"), "__approve_joint_action", &args);
    let consent = Consent {
        assertion: w.alice.pk.assert(&signed.challenge().unwrap()),
        statement: signed,
        at: 0,
    };
    let forge = SystemCmd::ApproveJointAction {
        account: joint.clone(),
        action,
        expires_at,
        actor: w.alice.id.clone(),
        at: expires_at - JOINT_ACTION_TTL_SECS,
        consent: serde_json::to_value(consent).unwrap(),
    };
    let node = &w.c.nodes[1].as_ref().unwrap().node;
    let _ok = node.sys_write(&forge).await.unwrap();
    let listed = w.actions(&joint).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[1]["args"], json!([]), "{listed:?}");
}

/// Stops the node that leads, waits until another does, and starts it again.
async fn change_leader(c: &mut Cluster, what: &str, leads: impl Fn(&calimero_node::Node) -> bool) {
    let leader = |c: &Cluster| {
        let mut nodes = c.nodes.iter();
        nodes.position(|r| r.as_ref().is_some_and(|r| leads(&r.node)))
    };
    let old = found(EVENTUALLY, what, || leader(c)).await;
    c.stop(old).await;
    let _new = found(EVENTUALLY, what, || leader(c).filter(|new| *new != old)).await;
    c.restart(old, |_| {}).await;
}

/// The joint account, an approval that waits and one already used are the cluster's: after
/// every node restarted and the system groups changed leader, the second approval completes the
/// action and the used one still counts for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_waiting_approval_survives_restarts_and_new_leaders() {
    let (mut w, joint) = World::jointly_owned().await;
    let (app, org) = (w.app.clone(), w.org.clone());
    let transfer = format!("apps/{app}/transfer");
    let upgrade = format!("apps/{app}/upgrade");
    let (alice, dave, erin) = (w.alice.id.clone(), w.dave.id.clone(), w.erin.id.clone());
    let out = json!({ "to": dave, "jointAccount": joint });
    one_of_two(w.alice.post(&transfer, out.clone()).await, &alice);
    let _ok = w.dave.post(&transfer, out.clone()).await.unwrap();
    let _ok = (w.dave.post(&transfer, json!({ "to": joint })).await).unwrap();
    let next = json!({ "version": V2, "jointAccount": joint });
    one_of_two(w.erin.post(&upgrade, next.clone()).await, &erin);
    let waits = |actions: Vec<Value>| {
        let mut upgrades = actions.into_iter().filter(|a| a["method"] == "__upgrade");
        upgrades.next().expect("the upgrade waits")
    };
    let before = waits(w.actions(&joint).await);

    for i in 0..3 {
        w.c.restart(i, |_| {}).await;
    }
    change_leader(&mut w.c, "a system leader", |n| n.system.status().is_leader).await;
    change_leader(&mut w.c, "a leader of the organization", |n| {
        n.leads_org(&org)
    })
    .await;
    for (who, node) in [
        (&mut w.alice, 0),
        (&mut w.dave, 1),
        (&mut w.erin, 2),
        (&mut w.bob, 1),
    ] {
        who.sign_in(&w.c, node).await;
    }

    assert_eq!(waits(w.actions(&joint).await), before);
    one_of_two(w.alice.post(&transfer, out).await, &alice);
    assert_eq!(w.owner_and_version().await, (joint.clone(), V1.to_owned()));
    let done = w.dave.post(&upgrade, next).await.unwrap();
    assert_eq!(done["status"], json!("ok"), "{done}");
    assert_eq!(w.owner_and_version().await, (joint, V2.to_owned()));
}

/// Why the operator may not restore an app the members of a joint account have.
const NOT_BY_THE_OPERATOR: &str = "the operator does not restore the apps of an organization a";

impl World {
    /// `who` keeps a file of `len` bytes in `app`: its id.
    async fn keep(who: &Person, app: &str, len: usize) -> String {
        let body = common::stream(len, 1);
        let put = (who.client)
            .call_with_body(app, "putBody", &json!({}), None, body)
            .await;
        s(&put.unwrap().result)
    }

    /// What `who` reads of a file `app` keeps; null of one it does not.
    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn read(who: &Person, app: &str, file: &str) -> Result<Value, Error> {
        let strong = Some(ViewsRequestConsistency::Strong);
        let args = Some(json!({ "id": file }));
        let read = who.client.apps().view(app, "fileInfo", args, strong, None);
        Ok(read.await?.result)
    }

    /// Every row of `app` once a node that leads it applied what was written.
    async fn state(&self, app: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
        let at = found(EVENTUALLY, "the app has a leader", || {
            self.c.app_leader(app)
        })
        .await;
        let node = &self.c.nodes[at].as_ref().unwrap().node;
        let applied = node.hosted(app).unwrap().status().applied;
        rows_on(&self.c, at, app, applied).await
    }

    /// Every node backs up all it holds, into one directory.
    async fn back_up(&self, store: &std::path::Path) {
        for running in self.c.nodes.iter().flatten() {
            let _report = running.node.backup_everything().await.unwrap();
            collect(running.node.config.backup_dir.as_ref().unwrap(), store);
        }
    }

    /// The operator restores `app` on the first node.
    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn restore(&self, app: &str, body: Value) -> Result<Value, Error> {
        restore(&self.c, 0, app, body).await.map_err(|e| *e)
    }

    /// The cluster lost and founded again from `store`, its people signed in again.
    async fn found_again(&mut self, store: &std::path::Path) {
        let name = self.c.configs[0].cluster.clone();
        for i in 0..self.c.nodes.len() {
            self.c.stop(i).await;
        }
        self.c = Cluster::start_with(3, |config| {
            config.cluster.clone_from(&name);
            config.restore_from = (config.node_id == 1).then(|| store.to_owned());
        })
        .await;
        for (who, node) in [
            (&mut self.alice, 0),
            (&mut self.dave, 1),
            (&mut self.erin, 2),
            (&mut self.bob, 1),
            (&mut self.carol, 2),
        ] {
            who.sign_in(&self.c, node).await;
        }
    }
}

/// The cluster of a joint account's organization is lost: the operator brings each of its apps back
/// from the last backup, whole, and its members reach them and act as before. While an app has its
/// data the operator restores it from nothing, before the founding and after its restore; one the
/// members gave to a person who took it out of the organization is restored as any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_apps_of_a_joint_account_come_back_after_a_founding_and_only_then() {
    let (mut w, joint) = World::jointly_owned().await;
    let (app, hall) = (w.app.clone(), w.hall.clone());
    let store = tempfile::tempdir().unwrap();
    let first = World::keep(&w.bob, &app, 1000).await;
    w.back_up(store.path()).await;
    let older = {
        let files = std::fs::read_dir(store.path().join(&app)).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|n| n.ends_with(".snap")).collect();
        names.sort();
        names.pop().expect("a backup of the app")
    };
    let second = World::keep(&w.dave, &app, 70_000).await;
    let in_hall = World::keep(&w.erin, &hall, 3000).await;
    w.back_up(store.path()).await;
    let read = World::read(&w.bob, &app, &second).await.unwrap();
    assert!(!read.is_null());
    let (rows, hall_rows) = (w.state(&app).await, w.state(&hall).await);
    let people = w.rows().await;

    let e = w.restore(&app, json!({ "backup": older })).await;
    denied(e, NOT_BY_THE_OPERATOR, "a living app");
    assert!(w.state(&app).await == rows, "nothing of it changed");

    w.found_again(store.path()).await;
    refused(
        World::read(&w.bob, &app, &second).await,
        "APP_RESTORING",
        "its data is in the backups alone",
    );
    for app in [&app, &hall] {
        let done = w.restore(app, json!({})).await.unwrap();
        assert_eq!(done["status"]["voters"].as_array().unwrap().len(), 3);
    }
    let back = w.state(&app).await;
    assert!(given_back(&back) == given_back(&rows), "every row is back");
    let back = w.state(&hall).await;
    assert!(given_back(&back) == given_back(&hall_rows));
    assert_eq!(w.rows().await, people);
    for who in [&w.alice, &w.bob, &w.dave, &w.erin] {
        let now = World::read(who, &app, &second).await.unwrap();
        assert_eq!(now, read, "{}", who.id);
        for (app, file) in [(&app, &first), (&hall, &in_hall)] {
            assert!(!World::read(who, app, file).await.unwrap().is_null());
        }
    }
    refused(
        World::read(&w.carol, &app, &second).await,
        "NOT_FOUND",
        "a stranger",
    );
    let _written = World::keep(&w.bob, &app, 2000).await;

    for body in [json!({}), json!({ "backup": older })] {
        let e = w.restore(&app, body).await;
        denied(e, NOT_BY_THE_OPERATOR, "it lives again");
    }
    let out = json!({ "to": w.alice.id, "jointAccount": joint });
    let transfer = format!("apps/{app}/transfer");
    let alice = w.alice.id.clone();
    one_of_two(w.alice.post(&transfer, out.clone()).await, &alice);
    let _ok = w.dave.post(&transfer, out).await.unwrap();
    let e = w.restore(&app, json!({ "backup": older })).await;
    denied(e, NOT_BY_THE_OPERATOR, "hers, in the organization still");

    let made = w.alice.client.orgs().create("Hers", None, None).await;
    let hers = s(&wire(made.unwrap())["orgId"]);
    let to = json!({ "toOrg": hers, "bringMembers": false });
    let _moved = (w.alice.post(&format!("apps/{app}/move"), to).await).unwrap();
    until(EVENTUALLY, "the app is in her organization", || {
        let node = &w.c.nodes[0].as_ref().unwrap().node;
        node.sys(|s| s.apps.records[&app].org == hers)
    })
    .await;
    let done = w.restore(&app, json!({ "backup": older })).await;
    assert_eq!(done.unwrap()["backup"]["name"], json!(older));
    let kept = World::read(&w.alice, &app, &first).await.unwrap();
    let gone = World::read(&w.alice, &app, &second).await.unwrap();
    assert!(!kept.is_null() && gone.is_null(), "as of that backup");
}

/// The minutes the backups are said to be of: a pack is named by its own alone.
const MINUTES: [u64; 2] = [10, 20];

impl World {
    /// Bob writes to `app` up to an entry whose digest its replicas record.
    async fn up_to_a_digest(&self, app: &str) -> At {
        loop {
            let _file = Self::keep(&self.bob, app, 100).await;
            let at = builds::now(&self.c, 0, app).await;
            if at.id.index % builds::EVERY == 0 {
                return at;
            }
        }
    }
}

/// An app of a joint account comes back from the state of its last proven minute. One that nothing
/// proves is not the operator's to take for its members, whatever the request says.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_joint_accounts_app_comes_back_from_a_proven_minute_only() {
    let (mut w, _joint) = World::jointly_owned().await;
    let (proven, unproven) = (w.app.clone(), w.hall.clone());
    let store = tempfile::tempdir().unwrap();
    let states = [
        w.up_to_a_digest(&proven).await,
        w.up_to_a_digest(&proven).await,
    ];
    builds::back_up(&w.c, 0, &proven, MINUTES[0], states.each_ref()).await;
    let had = states[1].rows.clone();
    let states = [
        w.up_to_a_digest(&unproven).await,
        w.up_to_a_digest(&unproven).await,
    ];
    builds::back_up_unproven(&w.c, 0, &unproven, MINUTES[1], states.each_ref()).await;
    w.back_up(store.path()).await;
    w.found_again(store.path()).await;

    let ops = builds::ops_at(&w.c, 0).await;
    let asked = json!({ "minute": MINUTES[0] });
    let built = builds::build(&ops, &proven, asked).await.unwrap();
    assert_eq!(built["proven"], json!(true), "{built}");
    let done = w.restore(&proven, json!({ "built": built["name"] })).await;
    assert_eq!(done.unwrap()["backup"]["name"], built["name"]);
    let back = builds::now(&w.c, 0, &proven).await.rows;
    assert!(given_back(&back) == given_back(&had), "every row is back");
    let _written = World::keep(&w.bob, &proven, 100).await;

    let asked = json!({ "minute": MINUTES[1], "unproven": true });
    let built = builds::build(&ops, &unproven, asked).await.unwrap();
    assert_eq!(built["proven"], json!(false), "{built}");
    let body = json!({ "built": built["name"], "unproven": true });
    refused(w.restore(&unproven, body).await, "NOT_PROVEN", "unproven");
}

/// An app that waits for its backup goes on waiting until the operator restores it, whatever
/// another node logs, and then its members have it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_node_ends_the_wait_of_a_joint_accounts_app_for_its_backup() {
    let (mut w, _joint) = World::jointly_owned().await;
    let app = w.app.clone();
    let store = tempfile::tempdir().unwrap();
    let file = World::keep(&w.bob, &app, 1000).await;
    w.back_up(store.path()).await;
    w.found_again(store.path()).await;
    let other = &w.c.nodes[1].as_ref().unwrap().node;
    let end = SystemCmd::FinishRestore {
        app_id: app.clone(),
        group: other.sys(|s| s.apps.records[&app].group),
        secrets_confirmed: false,
    };
    let ended = other.sys_write(&end).await;
    assert!(ended.is_err(), "no restore of it began");
    let _done = w.restore(&app, json!({})).await.unwrap();
    let back = World::read(&w.bob, &app, &file).await.unwrap();
    assert!(!back.is_null());
}
