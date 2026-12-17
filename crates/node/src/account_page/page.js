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
  // The admission the deployment's gate sent the person back with (`#admission=…&expires=…`),
  // read once and taken off the address bar.
  var admission = (function () {
    var q = new URLSearchParams(location.hash.replace(/^#/, ""));
    var sig = q.get("admission"), exp = Number(q.get("expires"));
    if (!sig || !exp) return null;
    history.replaceState(null, "", location.pathname);
    return { signature: sig, expiresAt: exp };
  })();
  // The gate still to pass before a passkey is made.
  function gated() { return model && model.gate && !model.gate.admitted && !admission; }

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
    var body = signUp() ? { name: $("name").value.trim() } : {};
    if (signUp() && admission && !(model.gate && model.gate.admitted)) body.admission = admission;
    var p = post("/begin", body).then(function (r) {
      if (r.status === 403 && r.body && r.body.error === "ADMISSION_REQUIRED") {
        // Spent, expired or not this request's: the next click goes to the gate again.
        // A gate named after the model was read is learnt here.
        admission = null;
        var to = r.body.details && r.body.details.gate;
        if (to) model.gate = { url: to, admitted: false };
        else if (model.gate) model.gate.admitted = false;
        $("go-label").textContent = "Continue";
      }
      if (r.status !== 200) throw refused(r);
      if (model.gate) model.gate.admitted = true;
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
    if (gated()) {
      busy(true, "Taking you to a quick check before your passkey…");
      leave(model.gate.url);
      return;
    }
    busy(true, "");
    var asked;
    if (confirming) asked = confirm(confirming);
    else {
      var ceremony = signUp() ? create : signIn;
      asked = (begun ? Promise.resolve(begun) : begin()).then(ceremony);
    }
    asked.then(function (r) {
      if (r.status !== 200) throw refused(r);
      if (r.body.setup) return offerSetup(r.body);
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
  // Right after a sign-up: a recovery code and a second passkey, both skippable. Each is
  // approved with the passkey just made; the session waits, sealed, in `redirect`.
  var setup = null;
  function setupPost(path, body) {
    return post("/setup/" + path, Object.assign({ setupKey: setup.key }, body || {}));
  }
  // A step-up the node asked for (412): the account's passkey over its challenge.
  function approve(r) {
    if (r.status !== 412) throw refused(r);
    var d = r.body.details;
    return prompt(function () {
      return navigator.credentials.get({ publicKey: {
        challenge: b64urlToBytes(d.challenge),
        rpId: d.rpId,
        allowCredentials: (d.allowCredentials || []).map(function (x) { return { type: "public-key", id: b64urlToBytes(x) }; }),
        userVerification: "required",
        timeout: 120000,
      } });
    }).then(function (cred) { return { challengeId: d.challengeId, assertion: assertion(cred) }; });
  }
  function setupBusy(on, text) {
    ["recovery-go", "passkey-go", "continue"].forEach(function (k) { $(k).disabled = on; });
    $("status").textContent = text || "";
  }
  function setupFailed(e) {
    if (e && e.again) { setupBusy(false, "Your browser wants one more tap before it shows the passkey prompt."); return; }
    setupBusy(false, String((e && e.message) || e));
  }
  function recovery() {
    setupBusy(true, "");
    setupPost("recovery").then(approve).then(function (confirm) {
      return setupPost("recovery", { confirm: confirm });
    }).then(function (r) {
      if (r.status !== 200) throw refused(r);
      $("recovery-code").textContent = r.body.code;
      $("recovery-code").hidden = false;
      $("recovery-go").hidden = true;
      $("recovery-note").textContent = "Shown this once. Write it down or keep it in a password manager.";
      $("setup-recovery").classList.add("ok");
      setupBusy(false, "");
    }).catch(setupFailed);
  }
  function secondPasskey() {
    setupBusy(true, "");
    setupPost("passkey/begin").then(function (r) {
      if (r.status !== 200) throw refused(r);
      var o = r.body.options, challengeId = r.body.challengeId;
      return prompt(function () {
        return navigator.credentials.create({ publicKey: {
          challenge: b64urlToBytes(o.challenge),
          rp: o.rp,
          user: { id: b64urlToBytes(o.user.id), name: o.user.name, displayName: o.user.displayName },
          pubKeyCredParams: o.pubKeyCredParams,
          excludeCredentials: (o.excludeCredentials || []).map(function (x) { return { type: "public-key", id: b64urlToBytes(x.id) }; }),
          attestation: o.attestation,
          authenticatorSelection: { residentKey: "required", userVerification: "preferred" },
          timeout: 120000,
        } });
      }).then(function (cred) {
        var finish = { challengeId: challengeId, registration: {
          attestationObject: bytesToB64url(cred.response.attestationObject),
          clientDataJson: bytesToB64url(cred.response.clientDataJSON),
        } };
        // The account's first passkey approves the new one (412, then the retry).
        return setupPost("passkey/finish", finish).then(approve).then(function (confirm) {
          return setupPost("passkey/finish", Object.assign({}, finish, { confirm: confirm }));
        });
      });
    }).then(function (r) {
      if (r.status !== 200) throw refused(r);
      $("passkey-go").hidden = true;
      $("passkey-note").textContent = "Added. Either passkey now signs in to your account.";
      $("setup-passkey").classList.add("ok");
      setupBusy(false, "");
    }).catch(setupFailed);
  }
  function continueToApp() {
    setupBusy(true, "Returning you to the app…");
    var back = setup.redirect;
    // The node forgets the request; the person goes back either way.
    setupPost("done").catch(function () {}).then(function () { leave(back); });
  }
  function offerSetup(body) {
    setup = { key: body.setup.key, redirect: body.redirect };
    ["lede", "name-box", "actions", "meta"].forEach(function (k) { $(k).hidden = true; });
    $("headline").textContent = "Account created";
    var name = (model.app && (model.app.name || model.app.package)) || "the app";
    $("lede").textContent = "Before you go back to " + name + ", add a way back into your account. You can do this later too.";
    $("lede").hidden = false;
    $("continue-label").textContent = "Continue to " + name;
    $("setup").hidden = false;
    $("status").textContent = "";
  }
  $("recovery-go").addEventListener("click", recovery);
  $("passkey-go").addEventListener("click", secondPasskey);
  $("continue").addEventListener("click", continueToApp);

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
      $("go-label").textContent = gated() ? "Continue" : "Create account with a passkey";
      if (gated()) $("lede").textContent = "First a quick check, then you make a passkey for your account here. " + name + " gets a session for itself.";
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
  $("name").addEventListener("change", function () { if (!confirming && !gated()) begin().catch(function () {}); });
  fetch(base + "/model", { credentials: "omit" })
    .then(function (r) { return r.json().then(function (j) { if (!r.ok) throw new Error(j.message || r.status); return j; }); })
    .then(function (m) { render(m); if (!gated()) return begin(); })
    .catch(function (e) {
      document.querySelectorAll(".host").forEach(function (h) { h.textContent = location.host; });
      if (!model) $("headline").textContent = "Nothing to do here";
      $("status").textContent = String(e.message || e);
    });
})();
