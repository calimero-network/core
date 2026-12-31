// What the node's own pages (consent, account) share: passkey and request plumbing.
"use strict";
var INSTANT_MS = 1000; // a refusal sooner than this came back with no prompt shown
var AGAIN = {}; // thrown by `passkeyPrompt` when the browser wants one more tap

function hostOf(u) { try { return new URL(u).host; } catch (e) { return String(u || ""); } }
function b64urlToBytes(s) {
  s = s.replace(/-/g, "+").replace(/_/g, "/");
  while (s.length % 4) s += "=";
  var bin = atob(s), out = new Uint8Array(bin.length);
  for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}
function bytesToB64url(buf) {
  var bytes = new Uint8Array(buf), bin = "";
  for (var i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}
function postJson(url, body) {
  return fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body || {}),
    credentials: "omit",
  }).then(function (r) { return r.json().then(function (j) { return { status: r.status, body: j }; }); });
}
function leave(url) {
  var u = new URL(url);
  if (u.protocol !== "https:" && u.protocol !== "http:") throw new Error("bad redirect");
  location.assign(u.href);
}
function assertionOf(cred) {
  return {
    credentialId: bytesToB64url(cred.rawId),
    authenticatorData: bytesToB64url(cred.response.authenticatorData),
    clientDataJson: bytesToB64url(cred.response.clientDataJSON),
    signature: bytesToB64url(cred.response.signature),
  };
}
// Asks the browser itself for a passkey (`kind`: "get" or "create"), never what a password manager
// extension put on `navigator.credentials`: LastPass answers there that a request is already pending
// when none is. mero-js's `browserPasskey` asks the same way, so an app and these pages reach the same passkeys.
function passkeyPrompt(kind, publicKey) {
  var started = Date.now();
  return CredentialsContainer.prototype[kind].call(navigator.credentials, { publicKey: publicKey }).catch(function (e) {
    if (e && e.name === "NotAllowedError" && Date.now() - started < INSTANT_MS) throw AGAIN;
    if (e && /already pending/i.test(e.message)) {
      throw new Error("another passkey prompt is still open in this tab. Close it, or reload this page, then try again.");
    }
    throw e;
  });
}
// ES256 alone when the node takes it: some password managers make an EdDSA passkey, then fail to sign with it.
function es256First(params) {
  var es256 = params.filter(function (p) { return p.alg === -7; });
  return es256.length ? es256 : params;
}
function refused(r) {
  var e = new Error((r.body && r.body.message) || "refused: " + r.status);
  e.reason = r.body && ((r.body.details && r.body.details.reason) || r.body.error);
  e.status = r.status;
  return e;
}
// What the page shows, read once from the node at `url`.
function loadModel(url) {
  return fetch(url, { credentials: "omit" })
    .then(function (r) {
      if (r.ok) return r.json();
      return r.json().catch(function () {}).then(function (j) { throw refused({ status: r.status, body: j }); });
    });
}
// Under a page that could not be read: `headline`, or, for a node that cannot answer now, a way
// to read it again. Only the person's click does.
function notLoaded(e, headline) {
  var wait = e.status === 503;
  document.getElementById("headline").textContent = wait ? "Try again in a moment" : headline;
  if (!wait) return;
  var again = document.createElement("button");
  again.type = "button";
  again.className = "primary";
  again.textContent = "Load again";
  again.addEventListener("click", function () { location.reload(); });
  var actions = document.getElementById("actions");
  actions.replaceChildren(again);
  actions.hidden = false;
}
// The passkey's signature over a challenge `o` from the node (base64url challenge, `rpId`, ...).
function getAssertion(o) {
  return passkeyPrompt("get", {
    challenge: b64urlToBytes(o.challenge),
    rpId: o.rpId,
    allowCredentials: (o.allowCredentials || []).map(function (x) { return { type: "public-key", id: b64urlToBytes(x) }; }),
    userVerification: o.userVerification,
    timeout: o.timeout,
  });
}
// A step-up the node asked for (412): the account's passkey over its challenge.
function stepUp(r, userVerification) {
  if (r.status !== 412) throw refused(r);
  var d = r.body.details;
  return getAssertion({
    challenge: d.challenge, rpId: d.rpId, allowCredentials: d.allowCredentials,
    userVerification: userVerification || "required", timeout: 120000,
  }).then(function (cred) { return { challengeId: d.challengeId, assertion: assertionOf(cred) }; });
}
// A new passkey for the account, made from the node's add-passkey options `o`.
function newPasskey(o) {
  return passkeyPrompt("create", {
    challenge: b64urlToBytes(o.challenge),
    rp: o.rp,
    user: { id: b64urlToBytes(o.user.id), name: o.user.name, displayName: o.user.displayName },
    pubKeyCredParams: es256First(o.pubKeyCredParams),
    excludeCredentials: (o.excludeCredentials || []).map(function (x) { return { type: "public-key", id: b64urlToBytes(x.id) }; }),
    attestation: o.attestation,
    authenticatorSelection: { residentKey: "required", userVerification: "preferred" },
    timeout: 120000,
  }).then(function (cred) {
    return {
      attestationObject: bytesToB64url(cred.response.attestationObject),
      clientDataJson: bytesToB64url(cred.response.clientDataJSON),
    };
  });
}
