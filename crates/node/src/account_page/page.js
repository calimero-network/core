// The node's account page. Everything shown comes from the node
// (`GET /account/{id}/model`); nothing here comes from the app. Text is set
// with textContent only. The passkey is made and used on this origin, under
// the cluster's rp-id; the session goes back to the app sealed to its key,
// so this page never sees what it carries.
"use strict";
(function () {
  var id = decodeURIComponent(location.pathname.split("/")[2] || "");
  var base = "/account/" + encodeURIComponent(id);
  var $ = function (sel) { return document.getElementById(sel); };
  var INSTANT_MS = 1000; // a refusal sooner than this came back with no prompt shown
  var model = null;
  // The ceremony asked before the click: browsers show a passkey prompt only
  // close to the click that asked for it.
  var begun = null, beginning = null;
  // A sign-up's confirmation, waiting for one more click.
  var confirming = null;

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
  function post(path, body) {
    return fetch(base + path, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body || {}),
      credentials: "omit",
    }).then(function (r) { return r.json().then(function (j) { return { status: r.status, body: j }; }); });
  }
  function refused(r) { return new Error((r.body && r.body.message) || "refused: " + r.status); }
  function leave(url) {
    var u = new URL(url);
    if (u.protocol !== "https:" && u.protocol !== "http:") throw new Error("bad redirect");
    location.assign(u.href);
  }
  function busy(on, text) {
    $("go").disabled = on; $("cancel").disabled = on; $("name").disabled = on;
    $("status").textContent = text || "";
  }
  function signUp() { return model && model.mode === "signUp"; }

  function begin() {
    begun = null;
    var p = post("/begin", signUp() ? { name: $("name").value.trim() } : {}).then(function (r) {
      if (r.status !== 200) throw refused(r);
      if (beginning === p) begun = r.body;
      return r.body;
    });
    p.catch(function () { if (beginning === p) beginning = null; });
    return (beginning = p);
  }
  function assertion(cred) {
    return {
      credentialId: bytesToB64url(cred.rawId),
      authenticatorData: bytesToB64url(cred.response.authenticatorData),
      clientDataJson: bytesToB64url(cred.response.clientDataJSON),
      signature: bytesToB64url(cred.response.signature),
    };
  }
  function prompt(fn) {
    var started = Date.now();
    return fn().catch(function (e) {
      if (e && e.name === "NotAllowedError" && Date.now() - started < INSTANT_MS) throw { again: true };
      throw e;
    });
  }
  // The new passkey signs the account it creates (the node's 412).
  function confirm(c) {
    var d = c.details;
    return prompt(function () {
      return navigator.credentials.get({ publicKey: {
        challenge: b64urlToBytes(d.challenge),
        rpId: d.rpId,
        allowCredentials: (d.allowCredentials || []).map(function (x) { return { type: "public-key", id: b64urlToBytes(x) }; }),
        userVerification: "preferred",
        timeout: 120000,
      } });
    }).then(function (cred) {
      confirming = null;
      var body = Object.assign({}, c.finish, { confirm: { challengeId: d.challengeId, assertion: assertion(cred) } });
      return post("/finish", body);
    });
  }
  function create(b) {
    var o = b.options;
    return prompt(function () {
      return navigator.credentials.create({ publicKey: {
        challenge: b64urlToBytes(o.challenge),
        rp: o.rp,
        user: { id: b64urlToBytes(o.user.id), name: o.user.name, displayName: o.user.displayName },
        pubKeyCredParams: o.pubKeyCredParams,
        timeout: o.timeout,
        attestation: o.attestation,
        authenticatorSelection: o.authenticatorSelection,
      } });
    }).then(function (cred) {
      var finish = { challengeId: b.challengeId, registration: {
        attestationObject: bytesToB64url(cred.response.attestationObject),
        clientDataJson: bytesToB64url(cred.response.clientDataJSON),
      } };
      return post("/finish", finish).then(function (r) {
        if (r.status !== 412) throw refused(r);
        confirming = { details: r.body.details, finish: finish };
        return confirm(confirming);
      });
    });
  }
  function signIn(b) {
    var o = b.options;
    return prompt(function () {
      return navigator.credentials.get({ publicKey: {
        challenge: b64urlToBytes(o.challenge),
        rpId: o.rpId,
        userVerification: o.userVerification,
        timeout: o.timeout,
      } });
    }).then(function (cred) {
      return post("/finish", { challengeId: b.challengeId, assertion: assertion(cred) });
    });
  }
  function go() {
    busy(true, "");
    var asked;
    if (confirming) asked = confirm(confirming);
    else {
      var ceremony = signUp() ? create : signIn;
      asked = (begun ? Promise.resolve(begun) : begin()).then(ceremony);
    }
    asked.then(function (r) {
      if (r.status !== 200) throw refused(r);
      finished();
      leave(r.body.redirect);
    }).catch(function (e) {
      if (e && e.again) {
        $("go-label").textContent = "Confirm with your passkey";
        busy(false, "Your browser wants one more tap before it shows the passkey prompt.");
        return;
      }
      // A spent ceremony: the next click begins a new one.
      if (!confirming) { begun = null; begin().catch(function () {}); }
      busy(false, String((e && e.message) || e));
    });
  }
  function finished() {
    document.querySelector(".sheet").classList.add("finished");
    ["who", "lede", "name-box", "actions", "meta"].forEach(function (k) { $(k).hidden = true; });
    $("done").hidden = false;
    $("headline").textContent = signUp() ? "Account created" : "Signed in";
    $("status").textContent = "Returning you to the app…";
  }
  function cancel() {
    busy(true, "");
    post("/cancel").then(function (r) {
      if (r.status !== 200) throw refused(r);
      leave(r.body.redirect);
    }).catch(function (e) { busy(false, e.message); });
  }
  function render(m) {
    model = m;
    document.querySelectorAll(".host").forEach(function (h) { h.textContent = location.host; });
    var app = m.app || {};
    var name = app.name || app.package;
    $("who-name").textContent = name;
    $("who-by").textContent = app.publisher ? "by " + app.publisher : "";
    $("avatar").textContent = (name || "?").trim().charAt(0).toUpperCase();
    $("who").hidden = false;
    var cluster = m.cluster || location.host;
    if (signUp()) {
      $("headline").textContent = "Create your account on " + cluster;
      $("lede").textContent = "Make a passkey for your account here. " + name + " gets a session for itself; your passkey stays with you.";
      $("name").value = m.name || "";
      $("name-box").hidden = false;
      $("go-label").textContent = "Create account with a passkey";
    } else {
      $("headline").textContent = "Sign in to " + cluster;
      $("lede").textContent = "Use your account's passkey. " + name + " gets a session for itself.";
      $("go-label").textContent = "Sign in with a passkey";
    }
    $("lede").hidden = false;
    $("returns").textContent = "Returns to " + hostOf(app.returnOrigin);
    var at = new Date(m.expiresAt * 1000).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
    $("expires").textContent = "Open until " + at;
    $("meta").hidden = false;
    $("actions").hidden = false;
    $("tech").hidden = false;
  }

  $("go").addEventListener("click", go);
  $("cancel").addEventListener("click", cancel);
  $("name").addEventListener("change", function () { if (!confirming) begin().catch(function () {}); });
  fetch(base + "/model", { credentials: "omit" })
    .then(function (r) { return r.json().then(function (j) { if (!r.ok) throw new Error(j.message || r.status); return j; }); })
    .then(function (m) { render(m); return begin(); })
    .catch(function (e) {
      document.querySelectorAll(".host").forEach(function (h) { h.textContent = location.host; });
      if (!model) $("headline").textContent = "Nothing to do here";
      $("status").textContent = String(e.message || e);
    });
})();
