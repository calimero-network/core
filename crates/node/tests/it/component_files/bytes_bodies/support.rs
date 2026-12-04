//! The fixture methods and helpers the byte-body tests share.

use super::*;

use calimero_sealed::file::{ARGS_HEADER, KEY_HEADER};

impl Fixture {
    /// Sets the cluster's byte caps through node 1 and waits until every node holds them.
    pub(in super::super) async fn set_byte_caps(&self, caps: Value) {
        let ops = self.c.client(1);
        ops.use_api_key("ops-secret").await;
        let _ok = ops
            .ops()
            .quotas_set(typed(caps.clone()), Some(&common::operator_sign))
            .await
            .unwrap();
        self.until("every node holds the caps", || {
            (0..3).all(|i| {
                let held = serde_json::to_value(self.node(i).sys(|s| s.fleet.quotas.clone()));
                caps.as_object()
                    .unwrap()
                    .iter()
                    .all(|(k, v)| held.as_ref().is_ok_and(|h| &h[k] == v))
            })
        })
        .await;
    }

    pub(in super::super) async fn body_call(
        &self,
        via: usize,
        method: &str,
        key: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<calimero_client::types::MethodResult, Box<calimero_client::Error>> {
        self.clients[via]
            .call_with_body(&self.app, method, &json!({}), key, bytes)
            .await
            .map_err(Box::new)
    }

    /// A `putBody` call whose body is sent as `content_type`.
    pub(super) async fn typed_body_call(
        &self,
        via: usize,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> calimero_client::types::MethodResult {
        let req = with_args(
            Request::new(Method::POST, format!("apps/{}/methods/putBody", self.app))
                .bytes(content_type.to_owned(), bytes),
        );
        let sent = self.clients[via].transport().json(req).await.unwrap();
        serde_json::from_value(sent).unwrap()
    }

    /// The content type the app and every node's record of file `id` give it.
    pub(super) async fn type_everywhere(
        &self,
        id: &str,
        index: u64,
    ) -> (Option<String>, Vec<Option<String>>) {
        let r = self.clients[0]
            .apps()
            .view(
                &self.app,
                "typeOf",
                Some(json!({ "id": id })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap();
        let in_app = r
            .result
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let mut on_nodes = Vec::new();
        for i in 0..3 {
            applied_on(self, i, index).await;
            on_nodes.push(self.mark(i, id).unwrap().file.content_type);
        }
        (in_app, on_nodes)
    }

    /// [`Self::body_call`] sent once: a `503` is the answer, not a reason for the client to wait
    /// and send it again.
    pub(super) async fn body_call_once(
        &self,
        via: usize,
        method: &str,
        key: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<calimero_client::types::MethodResult, Box<calimero_client::Error>> {
        let mut req = with_args(
            Request::new(Method::POST, format!("apps/{}/methods/{method}", self.app))
                .bytes("application/octet-stream", bytes),
        );
        if let Some(key) = key {
            req = req.header(
                HeaderName::from_static(KEY_HEADER),
                HeaderValue::from_str(key).unwrap(),
            );
        }
        let sent = self.clients[via].transport().json(req).await;
        sent.map(|v| serde_json::from_value(v).unwrap())
            .map_err(Box::new)
    }
}

/// `req` with empty args in the header a byte-body call carries them in.
fn with_args(req: Request) -> Request {
    req.header(
        HeaderName::from_static(ARGS_HEADER),
        HeaderValue::from_str(&calimero_identity::b64url(b"{}")).unwrap(),
    )
}

/// Alice owns an app of a shared organization, and bob (a member) can call it.
pub(in super::super) async fn shared_app(
    f: &Fixture,
) -> (calimero_client::Client, String, String, String) {
    let alice = &f.clients[0];
    let (bob, mut bob_pk) = signed_up(&f.c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut pk = f.passkey.lock().await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut *pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let _s = bob.sign_in(&mut bob_pk).await;
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-files"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "files", "bundle": bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _ok = alice
        .apps()
        .access(&app, vec![typed(json!({ "kind": "org" }))])
        .await
        .unwrap();
    (bob, bob_id, org, app)
}

/// A body that reached a node as a forwarded call, with a mark of `n`'s one segment.
pub(super) fn forwarded(f: &Fixture, method: &str, account: String, mark: FileMark) -> CallRequest {
    CallRequest {
        body: Some(CallBody {
            mark,
            uploader: account.clone(),
            sources: Vec::new(),
            known: false,
        }),
        ..CallRequest::new(
            f.app.clone(),
            method.to_owned(),
            json!({ "len": "10", "seed": "1" }),
            Caller::Account { account },
        )
    }
}

/// A body stored on `node` as the call API stores it: its mark, the hold, the account.
pub(super) async fn stored(
    f: &Fixture,
    node: usize,
    bytes: Vec<u8>,
) -> (FileMark, Box<dyn Send>, String) {
    let account = f.account().await;
    let app = f.node(node).sys(|s| s.apps.records[&f.app].clone());
    let (mark, hold) = f
        .node(node)
        .store_body(&app, axum::body::Bytes::from(bytes), &account, None)
        .await
        .unwrap();
    (mark, Box::new(hold), account)
}

pub(super) fn body_call_of(
    f: &Fixture,
    method: &str,
    key: Option<&str>,
    body: (FileMark, String),
) -> CallRequest {
    let (mark, uploader) = body;
    CallRequest {
        idempotency_key: key.map(str::to_owned),
        body: Some(CallBody {
            mark,
            uploader: uploader.clone(),
            sources: Vec::new(),
            known: false,
        }),
        ..CallRequest::new(
            f.app.clone(),
            method.to_owned(),
            json!({}),
            Caller::Account { account: uploader },
        )
    }
}

/// A key of the fixture's account and the body call it would forward, with `uploader` as the name
/// the body is recorded under.
pub(super) async fn key_body_call(
    f: &Fixture,
    pipeline: bool,
    plain_name: bool,
) -> Result<calimero_node::component::Applied, calimero_node::error::ApiError> {
    let spec = if pipeline {
        json!({ "apps": [f.app], "pipelines": ["p"] })
    } else {
        json!({ "apps": [f.app] })
    };
    let key_id = f.clients[0]
        .auth()
        .apikey_create(typed(spec), Some(&mut *f.passkey.lock().await))
        .await
        .map(|k| k.key_id)
        .unwrap();
    let account = f.account().await;
    let uploader = if plain_name {
        account.clone()
    } else {
        format!("{account}#{key_id}")
    };
    let app = f.node(0).sys(|s| s.apps.records[&f.app].clone());
    let (mark, _hold) = f
        .node(0)
        .store_body(
            &app,
            axum::body::Bytes::from(stream(1_000, 9)),
            &uploader,
            None,
        )
        .await
        .unwrap();
    let req = CallRequest {
        body: Some(CallBody {
            mark,
            uploader,
            sources: Vec::new(),
            known: false,
        }),
        ..CallRequest::new(
            f.app.clone(),
            "putBody".to_owned(),
            json!({}),
            Caller::ApiKey {
                key: key_id,
                account,
            },
        )
    };
    f.node(0).call_component(&req).await
}
