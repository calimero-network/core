// The node's account screens. Everything shown comes from the node
// (`POST /account/manage/model`); text is set with textContent only. The
// passkey is used on this origin, under the cluster's rp-id; every change is
// approved with a passkey here. The key the sign-in answers lives in memory
// only: reloading the page signs out.
"use strict";
(function () {
  var $ = function (sel) { return document.getElementById(sel); };
  var INSTANT_MS = 1000; // a refusal sooner than this came back with no prompt shown
  var TIMEOUT_MS = 120000;
  var key = null;

  document.querySelectorAll(".host").forEach(function (h) { h.textContent = location.host; });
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
  function raw(path, body) {
    return fetch("/account/manage/" + path, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(Object.assign(key ? { key: key } : {}, body || {})),
      credentials: "omit",
    });
  }
  function post(path, body) {
    return raw(path, body).then(function (r) { return r.json().then(function (j) { return { status: r.status, body: j }; }); });
  }
  function refused(r) { return new Error((r.body && r.body.message) || "refused: " + r.status); }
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
      if (e && e.name === "NotAllowedError" && Date.now() - started < INSTANT_MS) throw new Error("Your browser wants one more tap: try again.");
      throw e;
    });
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
        timeout: TIMEOUT_MS,
      } });
    }).then(function (cred) { return { challengeId: d.challengeId, assertion: assertion(cred) }; });
  }
  // A change: asked, approved with a passkey, asked again with the approval.
  function approved(path, body) {
    return post(path, body).then(approve).then(function (confirm) {
      return post(path, Object.assign({}, body, { confirm: confirm }));
    }).then(function (r) { if (r.status !== 200) throw refused(r); return r.body; });
  }
  function busy(on, text) {
    document.querySelectorAll("button").forEach(function (b) { b.disabled = on; });
    $("status").textContent = text || "";
  }
  function failed(e) { busy(false, String((e && e.message) || e)); }
  function when(t) { return t ? new Date(t * 1000).toLocaleDateString() : "before this was kept"; }
  function fact(title, sub, actions) {
    var li = document.createElement("li"); li.className = "fact";
    var ic = document.createElement("div"); ic.className = "fact-ic"; ic.setAttribute("aria-hidden", "true");
    var body = document.createElement("div");
    var t = document.createElement("p"); t.className = "fact-t"; t.textContent = title;
    var s = document.createElement("p"); s.className = "fact-s"; s.textContent = sub;
    body.appendChild(t); body.appendChild(s);
    if (actions && actions.length) {
      var row = document.createElement("div"); row.className = "row-act";
      actions.forEach(function (a) {
        var b = document.createElement("button"); b.type = "button"; b.className = "secondary";
        b.textContent = a.label; b.addEventListener("click", a.run);
        if (a.id) b.dataset.testid = a.id;
        row.appendChild(b);
      });
      body.appendChild(row);
    }
    li.appendChild(ic); li.appendChild(body);
    return li;
  }
  function fill(list, items, empty) {
    var ul = $(list); ul.textContent = "";
    if (!items.length) { ul.appendChild(fact(empty, "")); return; }
    items.forEach(function (i) { ul.appendChild(i); });
  }

  function render(m) {
    $("headline").textContent = m.account.name || "Your account";
    $("lede").textContent = "Signed in on " + location.host + ". Every change here asks your passkey.";
    fill("passkeys", m.passkeys.map(function (p) {
      var last = m.passkeys.length === 1;
      return fact(p.label || "Passkey " + p.id.slice(0, 8), "Added " + when(p.addedAt) + (p.lastSignInAt ? " · last used " + when(p.lastSignInAt) : ""),
        last ? [] : [{ label: "Remove", id: "remove-" + p.id, run: function () { removePasskey(p.id); } }]);
    }), "No passkeys");
    $("recovery-t").textContent = m.recoveryCode ? "A recovery code is set" : "No recovery code yet";
    $("recovery-go").textContent = m.recoveryCode ? "Replace the recovery code" : "Create a recovery code";
    fill("orgs", m.orgs.map(function (o) {
      return fact(o.name || o.orgId, (o.personal ? "Personal · " : "") + o.role);
    }), "No organizations");
    fill("apps", m.apps.map(function (a) {
      return fact(a.name || a.appId, a.orgName || a.org, a.manages ? [{ label: "Export", id: "export-" + a.appId, run: function () { exportApp(a); } }] : []);
    }), "No apps");
    $("signin").hidden = true;
    $("screens").hidden = false;
  }
  function load() {
    return post("model").then(function (r) { if (r.status !== 200) throw refused(r); render(r.body); busy(false, ""); });
  }

  function signIn() {
    busy(true, "");
    post("begin").then(function (r) {
      if (r.status !== 200) throw refused(r);
      var o = r.body.options, challengeId = r.body.challengeId;
      return prompt(function () {
        return navigator.credentials.get({ publicKey: {
          challenge: b64urlToBytes(o.challenge), rpId: o.rpId, userVerification: o.userVerification, timeout: o.timeout,
        } });
      }).then(function (cred) { return post("finish", { challengeId: challengeId, assertion: assertion(cred) }); });
    }).then(function (r) {
      if (r.status !== 200) throw refused(r);
      key = r.body.key;
      return load();
    }).catch(failed);
  }
  function addPasskey() {
    busy(true, "");
    post("passkey/begin").then(function (r) {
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
          timeout: TIMEOUT_MS,
        } });
      }).then(function (cred) {
        return approved("passkey/finish", { challengeId: challengeId, registration: {
          attestationObject: bytesToB64url(cred.response.attestationObject),
          clientDataJson: bytesToB64url(cred.response.clientDataJSON),
        } });
      });
    }).then(load).catch(failed);
  }
  function removePasskey(id) {
    busy(true, "");
    approved("passkey/remove", { credentialId: id }).then(load).catch(failed);
  }
  function recovery() {
    busy(true, "");
    approved("recovery").then(function (body) {
      return load().then(function () {
        $("recovery-code").textContent = body.code;
        $("recovery-code").hidden = false;
        $("recovery-s").textContent = "Shown this once. Write it down or keep it in a password manager; any code before it no longer works.";
      });
    }).catch(failed);
  }
  // The whole instance as one file, as `POST /apps/{app}/export` streams it.
  function exportApp(a) {
    busy(true, "");
    post("export", { app: a.appId }).then(approve).then(function (confirm) {
      busy(true, "Exporting " + (a.name || a.appId) + "…");
      return raw("export", { app: a.appId, confirm: confirm });
    }).then(function (r) {
      if (!r.ok) return r.json().then(function (j) { throw refused({ status: r.status, body: j }); });
      return r.blob();
    }).then(function (blob) {
      var link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = (a.name || a.appId) + ".export";
      document.body.appendChild(link); link.click(); link.remove();
      setTimeout(function () { URL.revokeObjectURL(link.href); }, 0);
      busy(false, "Exported.");
    }).catch(failed);
  }
  function signOut() {
    busy(true, "");
    post("signout").catch(function () {}).then(function () { key = null; location.reload(); });
  }

  $("go").addEventListener("click", signIn);
  $("passkey-add").addEventListener("click", addPasskey);
  $("recovery-go").addEventListener("click", recovery);
  $("signout").addEventListener("click", signOut);
})();
