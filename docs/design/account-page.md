# Account passkeys made on the node's own page

Status: proposal.

## The problem

A person who signs up inside an app can't approve anything afterwards.

An app's sign-up runs the passkey ceremony on the app's own page (`<PasskeySignIn>` in the
apps' `@calimero-apps/passkey`, through `/auth/passkey/register/{begin,finish}` with the page's
`origin`). The node records that passkey as **held to the app's site**
(`Account::passkey_sites`, [Registered origins](../src/content/docs/protocol/identities.mdx)).
A site-held passkey answers on that site alone, never on the cluster's own pages.

Everything an app may not do with its package-bound session goes through the node's
[consent page](../src/content/docs/protocol/consent-page.mdx): creating an organization, inviting
people, joining with an invite, approving a release or an outbound host. The consent page runs
on the node's origin and accepts only passkeys with no site. So an account whose only passkeys
were made inside apps can never approve anything:

```mermaid
sequenceDiagram
    autonumber
    actor P as Person
    participant A as App page (label.apps domain)
    participant N as Node API
    participant C as Consent page (node origin)
    P->>A: Create account
    A->>N: register/begin { origin: app }
    A->>P: browser prompt: create passkey (rpId calimero.network)
    A->>N: register/finish
    N-->>A: account + package-bound session
    Note over N: passkey_sites[cred] = the app's site
    P->>A: Create workspace
    A->>N: POST /consent/requests { kind: createOrg }
    N-->>A: { url }
    A->>C: navigate
    C->>N: POST /consent/{id}/approve
    N-->>C: 412 CONFIRM_REQUIRED (allowCredentials: the app-made passkey)
    C->>P: browser prompt: the same passkey (its rpId matches)
    C->>N: approve { confirm }
    N-->>C: 403 ASSERTION_REFUSED "this passkey was registered for another site"
```

The same person with a passkey made on a cluster page (the Cloud console, for one) has no
trouble: that passkey has no site, so it signs in on the app's page *and* approves on the
consent page. Accounts made inside apps are the ones that break, and every app's sign-up makes
one.

Telling the person to "add a passkey on your account page" doesn't help:

- **Adding a passkey is refused.** A package-bound session may not manage credentials.
- **There is no page to add it on.** The person can't sign in on a cluster page, because their
  only passkey doesn't answer there.
- **No console is guaranteed.** A self-hosted cluster has none, and an app's users shouldn't
  need a developer console account at all.

## Why the site rule stays

The rule is right and this proposal keeps it. A passkey ceremony is blind: the browser shows a
site name and a fingerprint prompt, not what the challenge commits to. An app's page is the
publisher's code. It decides what the person believes they approve, and it may run a software
authenticator that signs whatever origin and rpId it is told. A passkey made there may be
the app's own key, not the person's. Letting it approve organization changes, releases or outbound
hosts would give the app the whole account. Holding it to its site is what stops that.

What is wrong is where the account's *first* passkey is made. An account-level credential has
to be made where no app code runs: on a page the node serves.

## Goals

- An account made from any app has a passkey that approves on the consent page.
- The app never runs the account-level passkey ceremony.
- Signing in on an app's page stays one prompt, as today.
- Works the same on Calimero Cloud and on a self-hosted cluster.
- Web, the browser extension and the mobile SDKs use one flow.

Not a goal: removing site-held passkeys. A site may still keep its own passkey as a
convenience device for an account that already has an account passkey.

## Proposal: the node's account page

The node serves one more static page beside the consent page: the **account page**, on the
node's own origin. It is the only place an account is created from an app. The app asks for
it, sends the person there, and gets back a session bound to its package.

```mermaid
sequenceDiagram
    autonumber
    actor P as Person
    participant A as App page
    participant N as Node API
    participant AP as Account page (node origin)
    P->>A: Create account
    A->>A: make holder key H (non-extractable) and one-time seal key S
    A->>N: POST /account/requests { package, returnTo, holderKey: H.pub, sealKey: S.pub, invite?, name? }
    N->>N: check returnTo is a host serving this package, or one of its registered origins
    N-->>A: { requestId, url, expiresAt }
    A->>AP: open url (same tab, or a popup on desktop)
    AP->>N: register/begin (no origin: the cluster's own rp-id)
    AP->>P: browser prompt: create passkey, shown under the node's address
    AP->>N: register/finish → 412, the new passkey approves its account
    Note over N: no site recorded: an account passkey
    N->>N: open a session bound to the package and to H, seal it to S
    N-->>AP: sealed result
    AP->>A: redirect returnTo#account=<requestId>&result=<sealed>
    A->>A: open with S, keep the refresh token bound to H
```

From then on:

- **Signing in on the app's page** works as it does for a console-made passkey: the passkey has
  no site, and it answers on the hosts the cluster serves. One prompt, no redirect.
- **Approving** on the consent page works, because the passkey has no site.

```mermaid
sequenceDiagram
    autonumber
    actor P as Person
    participant A as App page
    participant N as Node API
    participant C as Consent page
    P->>A: Sign in with passkey
    A->>N: login/begin, login/finish (account passkey, no site)
    N-->>A: package-bound session
    P->>A: Create workspace
    A->>N: POST /consent/requests { kind: createOrg }
    A->>C: navigate
    C->>P: browser prompt: the account passkey
    C->>N: approve { confirm }
    N-->>C: approval logged
    C->>A: returnTo?request_id=…&result=approved
```

### Registered origins and custom domains

A developer's own domain has its own rp-id, so a cluster passkey can't sign in there directly.
On those origins **signing in** also goes through the account page: `POST /account/requests`
with `mode: "signIn"`. The page asks for the account passkey on the node's origin and hands back
a package-bound session the same way. The origin may still offer its own site-held passkey as a
second device ("sign in here faster next time"), for an account that already has an account
passkey.

```mermaid
flowchart LR
    start([Visitor on an app]) --> where{Page served by the cluster?}
    where -- "yes: label.apps domain" --> acct{Account here?}
    acct -- no --> page[Account page: create passkey] --> back[Back to the app, signed in]
    acct -- yes --> direct[Sign in on the app page: one prompt] --> in([Signed in])
    back --> in
    where -- "no: custom domain, registered origin" --> page2[Account page: sign in or create] --> back2[Back to the app, signed in] --> in
    in --> approve[Org, invite, release, outbound] --> consent[Consent page: account passkey] --> done([Approved])
```

### Extension and mobile

Both already open a web page for sign-in: the extension opens the app's page in a window, and
mobile opens it in the system sheet (`ServedPageHandoff`, sealed to a one-time key). The extension
needs no change: the window lands on the app page, which now sends sign-ups to the account
page. Mobile's sign-up opens the account page in the sheet directly, with its app scheme as
`returnTo` (the callbacks a package's manifest names, as for the consent page).

## The node

| Piece | What |
| --- | --- |
| `POST /account/requests` | No session. `{ package, returnTo, holderKey, sealKey, mode: "signUp" \| "signIn", invite?, name? }`. Checks `returnTo` (a served host of the package, one of its registered origins, or a callback its manifest names), the sign-up policy for `signUp`, and the same rate limits as sign-up. Answers `{ requestId, url, expiresAt }`. Held in the issuing node's memory for 10 minutes, decided once, like a consent request. |
| `GET /account/{id}` | Static HTML compiled into `merod`, with the consent page's headers: hashed inline script and style, `default-src 'none'`, `connect-src 'self'`, `frame-ancestors 'none'`, `no-store`. It shows which app sent the person (the package's display name and publisher from its newest release) and the cluster's name. |
| The ceremony | The existing `register/*` and `login/*` routes with no `origin`, so the cluster's rp-id and no site. The sign-up's `412` is approved on the same page, as an app's sign-up is today. |
| The handoff | On success the node opens a session bound to the package (`SessionClaims::app`, and the origin for a registered one) and to `holderKey`. It seals the refresh token to `sealKey` (ECDH P-256 + AES-GCM, as the served-page handoff does), and the page redirects to `returnTo` with the result in the fragment. Only the requesting app can open it, and only with the holder key can it be refreshed. |
| Feature gate | A cluster version feature (`accountPage`). Below it `POST /account/requests` is `404` and clients keep today's in-app sign-up. |

## The clients

- `mero-js`: `client.accountPage.request(...)` and `client.accountPage.finish(fragment)`, which
  opens the result and stores the session as `signUp` does now.
- `@calimero-apps/passkey` `<PasskeySignIn>`: "Create your account" opens the account page.
  "Sign in with passkey" stays on the app page for served hosts, and opens the account page on a
  registered origin. The invite and `askName` travel with the request. A node without the
  feature falls back to the current flow.
- `mero-swift` and `mero-kotlin`: a sign-up that opens the account page in the system sheet,
  sharing the consent page's callback handling.
- Errors: a site-only account reaching the consent page gets "Your passkey for this account was
  made inside an app, so it can't approve here. Create an account passkey on the account page,
  then approve again." The wording names no console, since a self-hosted cluster has none.

## Accounts that exist already

Accounts made inside apps before this hold only site passkeys. Three ways to give them an
account passkey, in order of preference:

1. **Recovery code.** If the account has one, the account page's recovery flow adds an account
   passkey (72 hours, as today). Rarely the case for an app-made account.
2. **Promotion on the account page.** `mode: "addAccountPasskey"`: the account page creates a
   new account passkey, and the account's existing site-held passkey approves adding it. The
   passkey would be accepted for this one ceremony, only where its rp-id is the cluster's (a
   page under the apps domain), with the page saying exactly what it adds. This bends the site
   rule once, and only toward a credential made by the person's own authenticator on the node's
   page. But a site passkey that was the app's software key could promote the app's own key. It
   needs a decision on whether that risk is acceptable, given that such an app already controls
   that account inside its package.
3. **Start over.** On clusters where these accounts are only test accounts, sign up again
   through the account page.

The recommendation is 3 now, where app-made accounts so far are test accounts, and 2 only if
real users are found holding site-only accounts.

## Alternatives considered

- **Let the consent page take site passkeys.** This removes the protection the site rule exists
  for: an app's page could approve organization changes with its own key.
- **WebAuthn Related Origin Requests.** Already turned down for registered origins: five
  registrable domains for the whole cluster, a list the node doesn't serve, and browser support
  is patchy. It also wouldn't help: the problem is who runs the ceremony, not which rp-id it uses.
- **Require a Cloud console account.** App users aren't developers, and self-hosted clusters
  have no console.
- **The account page in an iframe.** It would need `publickey-credentials-create` delegated by
  the app, which puts the frame under the app's control and goes against the consent page's
  `frame-ancestors 'none'`. A redirect or popup shows the node's address in the browser bar.

## Rollout

1. Node: `POST /account/requests`, the account page, the sealed handoff, behind `accountPage`.
   Tests: sign up through the page, then `createOrg` on the consent page with that passkey.
   Refuse a `returnTo` outside the package's hosts. Make sure a result sealed to another key
   can't be opened.
2. `mero-js` and `@calimero-apps/passkey`: sign-up through the account page, fallback below the
   feature. The cloud smoke's create-workspace test signs up through the page.
3. Mobile SDKs: the same flow in the system sheet, kept identical in Swift and Kotlin.
4. Docs: the identities and consent page pages describe the account page. The site-only error
   says what to do.

## Open questions

- Popup or same-tab redirect on desktop web: a popup keeps the app's state, and a redirect is
  sturdier under popup blockers. The proposal allows both, with redirect as the fallback.
- Whether the account page should also be where a person manages their passkeys and recovery
  code without a console. It would serve self-hosted clusters too.
- Promotion (option 2 above): yes or no.
