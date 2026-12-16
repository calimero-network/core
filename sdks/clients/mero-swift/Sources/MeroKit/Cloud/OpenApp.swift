import Foundation

// Opening an app from a deployment in one call: a stranger makes a passkey
// and lands in an instance of their own; a returning person lands in theirs,
// or picks one of several. Port of mero-js `client/open-app.ts`.
//
// The flow (``CalimeroClient/openApp(_:)``) renders nothing. Each call
// answers the step the app shows next (``OpenAppStep``). A native app has no
// page path: the workspace (an instance's app id) comes from a deep link
// (``OpenAppOptions/workspace``) or a ``WorkspaceStore``. A person with no
// instance gets one the session creates itself: a session opened on the
// package's frontend creates instances of that package, and the consent page
// would refuse a passkey made on the app's page.
//
// Core's shapes: `GET /apps?package=` (``AppInfo``, every page) and
// `POST /apps` with `{ package, deployment, name, newOrg }` (`AppCreated`). See
// [Sessions and authority](https://calimero-network.github.io/core/protocol/sessions-and-authority/)
// and [Registered origins](https://calimero-network.github.io/core/protocol/identities/#registered-origins).

/// How ``CalimeroClient/openApp(_:)`` starts when no session is held.
/// (== mero-js `OpenAppOptions.start`.)
public enum OpenAppStart: String, Sendable, Equatable {
    /// A "Sign in" button: try the passkey, and sign up when the cluster does
    /// not know it (``PasskeyUnknownHere``).
    case signIn
    /// "Get started": make a passkey at once.
    case signUp
}

/// The organization made with a new instance.
public enum OpenAppNewOrg: Sendable, Equatable {
    /// One named as the instance (the default).
    case sameAsInstance
    /// One named so.
    case named(String)
    /// None: the person's only organization, or a new one when they are in none.
    case none
}

/// The instance created for a person who has none (`POST /apps`).
/// (== mero-js `OpenAppOptions.install`.)
public struct OpenAppInstall: Sendable, Equatable {
    /// The instance's name; `nil` names it as the package.
    public var name: String?
    /// The new organization made with it.
    public var newOrg: OpenAppNewOrg
    /// An organization the person is in, to put the instance in instead of a new one.
    public var org: String?
    /// `init` arguments for the new instance.
    public var initArgs: JSONValue?

    public init(
        name: String? = nil, newOrg: OpenAppNewOrg = .sameAsInstance, org: String? = nil, initArgs: JSONValue? = nil
    ) {
        self.name = name
        self.newOrg = newOrg
        self.org = org
        self.initArgs = initArgs
    }
}

/// How ``CalimeroClient/openApp(_:)`` runs. (== mero-js `OpenAppOptions`.)
public struct OpenAppOptions: Sendable {
    /// The person's passkeys (MeroKitUI's `PlatformPasskey`).
    public var passkey: any PasskeyProvider
    /// The package the app is the frontend of.
    public var package: String
    /// The deployment new instances are created from, and the sign-up comes
    /// through. Without one a person with no instance gets
    /// ``OpenAppStep/noDeployment``.
    public var deployment: String?
    /// How to start when no session is held.
    public var start: OpenAppStart
    /// The account's name, for a sign-up.
    public var name: String
    /// An invite token for the sign-up, where the cluster's policy asks for one.
    public var invite: String?
    /// The admission a gate signed, when it is known before the sign-up (``AdmissionRequired``).
    public var admission: String?
    /// The web origin the ceremonies name
    /// (``CalimeroClient/signIn(_:origin:)``); a native app leaves it `nil`.
    public var origin: String?
    /// The instance created for a person who has none.
    public var install: OpenAppInstall
    /// The workspace (an instance's app id) to open when the person has it,
    /// from a deep link (``workspaceFromPath(_:)``).
    public var workspace: String?
    /// Where the opened workspace is kept for `package`, and read back when
    /// ``workspace`` is `nil`.
    public var workspaceStore: (any WorkspaceStore)?

    public init(
        passkey: any PasskeyProvider, package: String, deployment: String? = nil, start: OpenAppStart = .signIn,
        name: String = "", invite: String? = nil, admission: String? = nil, origin: String? = nil,
        install: OpenAppInstall = OpenAppInstall(), workspace: String? = nil,
        workspaceStore: (any WorkspaceStore)? = nil
    ) {
        self.passkey = passkey
        self.package = package
        self.deployment = deployment
        self.start = start
        self.name = name
        self.invite = invite
        self.admission = admission
        self.origin = origin
        self.install = install
        self.workspace = workspace
        self.workspaceStore = workspaceStore
    }
}

/// What the app shows next, as ``CalimeroClient/openApp(_:)`` answers it.
/// (== mero-js `OpenAppStep`.)
public enum OpenAppStep: Sendable {
    /// Show instance `appId` (kept in ``OpenAppOptions/workspaceStore``).
    /// `app` is the instance as `GET /apps` lists it; `signedUp` says this
    /// call made the account.
    case open(appId: String, app: AppInfo?, signedUp: Bool)
    /// Several instances: show a picker; ``OpenAppPick/choose(_:)`` opens one.
    case pick(OpenAppPick)
    /// The deployment takes new accounts only with a gate's admission, bound
    /// to the new passkey: run the gate's step, then
    /// ``OpenAppAdmission/retry(_:)``. Nothing was made.
    case needsAdmission(OpenAppAdmission)
    /// The deployment holds as many instances as it may now: "full, try again later".
    case full(InstancesFull)
    /// The person dismissed the passkey prompt at this step.
    case cancelled(OpenAppStart)
    /// No instance, and no deployment to create one from.
    case noDeployment
}

/// ``OpenAppStep/pick(_:)``: the instances to choose from.
public struct OpenAppPick: Sendable {
    /// The person's instances of the package.
    public let apps: [AppInfo]
    let open: @Sendable (String) -> OpenAppStep

    /// Open instance `appId` (kept in ``OpenAppOptions/workspaceStore``):
    /// ``OpenAppStep/open(appId:app:signedUp:)``. Throws for an id not offered.
    public func choose(_ appId: String) throws -> OpenAppStep {
        guard apps.contains(where: { $0.appId == appId }) else {
            throw AccountError.invalidInput("\(appId) is not one of the instances offered")
        }
        return open(appId)
    }
}

/// ``OpenAppStep/needsAdmission(_:)``: the gate's refusal and the sign-up to finish.
public struct OpenAppAdmission: Sendable {
    public let error: AdmissionRequired
    /// The new passkey's registration, which the gate's admission binds.
    public let registration: RegistrationJSON
    let finish: @Sendable (String) async throws -> OpenAppStep

    /// Finish the same sign-up (its challenge and registration) with the
    /// gate's `admission`, then go on as ``CalimeroClient/openApp(_:)`` does.
    public func retry(_ admission: String) async throws -> OpenAppStep {
        try await finish(admission)
    }
}

/// One workspace a switcher lists: an instance of the package, with its name
/// and organization. (== mero-js `Workspace`.)
public struct Workspace: Sendable, Equatable, Identifiable {
    public var appId: String
    public var name: String
    /// The organization's id.
    public var org: String
    /// The organization's name, when ``CalimeroClient/workspaces(_:orgNames:)`` could read it.
    public var orgName: String?
    /// The deployment the instance was created from, `nil` for none.
    public var deployment: String?
    /// The instance as `GET /apps` lists it.
    public var app: AppInfo

    public var id: String { appId }

    public init(appId: String, name: String, org: String, orgName: String?, deployment: String?, app: AppInfo) {
        self.appId = appId
        self.name = name
        self.org = org
        self.orgName = orgName
        self.deployment = deployment
        self.app = app
    }
}

/// The prefix ``UserDefaultsWorkspaceStore`` keeps a package's workspace
/// under: `calimero.workspace.<package>`.
public let workspaceStorageKeyPrefix = "calimero.workspace."

/// Where ``CalimeroClient/openApp(_:)`` keeps the workspace (an instance's
/// app id) opened for each package, so the next launch opens it again: a
/// native app's `/w/{appId}`.
public protocol WorkspaceStore: Sendable {
    func load(_ package: String) -> String?
    func save(_ package: String, appId: String)
    func clear(_ package: String)
}

/// A ``WorkspaceStore`` in the app's user defaults.
public struct UserDefaultsWorkspaceStore: WorkspaceStore {
    /// The defaults suite; `nil` for the standard defaults.
    public let suiteName: String?
    public let keyPrefix: String

    public init(suiteName: String? = nil, keyPrefix: String = workspaceStorageKeyPrefix) {
        self.suiteName = suiteName
        self.keyPrefix = keyPrefix
    }

    private var defaults: UserDefaults { suiteName.flatMap { UserDefaults(suiteName: $0) } ?? .standard }

    public func load(_ package: String) -> String? { defaults.string(forKey: keyPrefix + package) }
    public func save(_ package: String, appId: String) { defaults.set(appId, forKey: keyPrefix + package) }
    public func clear(_ package: String) { defaults.removeObject(forKey: keyPrefix + package) }
}

/// A ``WorkspaceStore`` in memory: for tests, or an app that keeps the
/// workspace within one launch only.
public final class MemoryWorkspaceStore: WorkspaceStore, @unchecked Sendable {
    private let lock = NSLock()
    private var workspaces: [String: String]

    /// `workspaces`: package → app id.
    public init(_ workspaces: [String: String] = [:]) { self.workspaces = workspaces }

    public func load(_ package: String) -> String? {
        lock.lock()
        defer { lock.unlock() }
        return workspaces[package]
    }

    public func save(_ package: String, appId: String) {
        lock.lock()
        defer { lock.unlock() }
        workspaces[package] = appId
    }

    public func clear(_ package: String) {
        lock.lock()
        defer { lock.unlock() }
        workspaces[package] = nil
    }
}

/// The path segment that keeps the chosen workspace: `…/w/{appId}`.
private let workspaceSegment = try! NSRegularExpression(pattern: "/w/([^/?#]+)")  // swiftlint:disable:this force_try

/// What `encodeURIComponent` leaves as it is.
private let uriComponent = CharacterSet(
    charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()")

/// The workspace (an instance's app id) `path` keeps, from its `/w/{appId}`
/// segment, percent-decoded, or `nil` (a deep link's path, say). The segment
/// may follow a version (`/1.0.0/w/{appId}`). (== mero-js `workspaceFromPath`.)
public func workspaceFromPath(_ path: String) -> String? {
    let whole = NSRange(path.startIndex..., in: path)
    guard let match = workspaceSegment.firstMatch(in: path, range: whole),
        let id = Range(match.range(at: 1), in: path)
    else { return nil }
    return String(path[id]).removingPercentEncoding
}

/// `path` keeping workspace `appId`: its `/w/{…}` segment replaced, or
/// `w/{appId}` added after it (`/1.0.0/` → `/1.0.0/w/{appId}`), the id
/// percent-encoded. (== mero-js `withWorkspace`.)
public func withWorkspace(_ path: String, appId: String) -> String {
    let segment = "/w/" + (appId.addingPercentEncoding(withAllowedCharacters: uriComponent) ?? appId)
    let whole = NSRange(path.startIndex..., in: path)
    if let match = workspaceSegment.firstMatch(in: path, range: whole), let range = Range(match.range, in: path) {
        return path.replacingCharacters(in: range, with: segment)
    }
    var trimmed = path
    while trimmed.hasSuffix("/") { trimmed.removeLast() }
    return trimmed + segment
}

extension CalimeroClient {
    /// Open the app from its deployment in one call: sign the person in (or
    /// up, when the cluster does not know their passkey, or with
    /// `start: .signUp`), find their instances of the package
    /// (`GET /apps?package=`, every page), open the one the deep link or the
    /// ``WorkspaceStore`` names or their only one, offer a pick among several,
    /// or create one from the deployment (`POST /apps { package, deployment,
    /// name, newOrg }`: a session opened on the package's frontend creates
    /// instances of that package), by default in a new organization the person
    /// owns. Answers the step the app shows next (``OpenAppStep``); it renders
    /// nothing.
    ///
    /// A sign-up names the deployment (`register/*`'s `deployment`, sent only
    /// when there is one); a gated deployment's `403 ADMISSION_REQUIRED` is
    /// ``OpenAppStep/needsAdmission(_:)``, and a full deployment's
    /// `409 INSTANCES_FULL` ``OpenAppStep/full(_:)``. A release that takes no
    /// new organization (`400 ORG_INSTANCE`) gets the person's only one, one
    /// that makes its own (`400 STANDALONE_INSTANCE`) is named none, and a
    /// person in several organizations naming none (`400 ORG_REQUIRED`) gets a
    /// new one. A passkey held to another site is thrown as
    /// ``PasskeySiteRefused``, never retried. (== mero-js `openApp`.)
    public nonisolated func openApp(_ options: OpenAppOptions) async throws -> OpenAppStep {
        guard !options.package.isEmpty else { throw AccountError.invalidInput("openApp needs the package") }
        let flow = OpenAppFlow(client: self, options: options)
        if await session != nil { return try await flow.afterSignIn(signedUp: false) }
        if options.start == .signUp { return try await flow.signUp() }
        do {
            try await signIn(options.passkey, origin: options.origin)
        } catch is PasskeyUnknownHere {
            return try await flow.signUp()
        } catch is PasskeyCancelled {
            return .cancelled(.signIn)
        }
        // `PasskeySiteRefused` and every other refusal reach the caller as they are: never retried.
        return try await flow.afterSignIn(signedUp: false)
    }

    /// The signed-in person's instances of `package`, for a workspace
    /// switcher: each with its name and organization, and with `orgNames`
    /// the organization's name where the session may read it
    /// (`GET /orgs/{org}?limit=1`; `nil` where it may not).
    /// (== mero-js `workspaces`.)
    public func workspaces(_ package: String, orgNames: Bool = false) async throws -> [Workspace] {
        let apps = try await listApps(package)
        var names: [String: String] = [:]
        if orgNames {
            var seen = Set<String>()
            for org in apps.compactMap(\.org) where seen.insert(org).inserted {
                // Not readable with this session: the switcher shows the id.
                if let name = try? await get("orgs/\(Self.seg(org))?limit=1")["name"]?.stringValue {
                    names[org] = name
                }
            }
        }
        return apps.map { app in
            Workspace(
                appId: app.appId, name: app.name, org: app.org ?? "", orgName: app.org.flatMap { names[$0] },
                deployment: app.deployment, app: app)
        }
    }

    /// `GET /apps?package=`, every page: the instances of `package` the caller reaches.
    func listApps(_ package: String) async throws -> [AppInfo] {
        try await allPages { page in
            let list = try await apps.list(package: package, cursor: page.cursor, limit: page.limit.map(Int64.init))
            return (try Self.reading([AppInfo].self, list.items), list.next)
        }
    }
}

/// The steps of ``CalimeroClient/openApp(_:)``.
private struct OpenAppFlow: Sendable {
    let client: CalimeroClient
    let options: OpenAppOptions

    private var package: String { options.package }
    private var deployment: String? { options.deployment.flatMap { $0.isEmpty ? nil : $0 } }

    /// Open `appId`, kept in the store for the package.
    func opened(_ appId: String, _ apps: [AppInfo], signedUp: Bool) -> OpenAppStep {
        options.workspaceStore?.save(package, appId: appId)
        return .open(appId: appId, app: apps.first { $0.appId == appId }, signedUp: signedUp)
    }

    func afterSignIn(signedUp: Bool) async throws -> OpenAppStep {
        let apps = try await client.listApps(package)
        let wanted = options.workspace ?? options.workspaceStore?.load(package)
        if let wanted, apps.contains(where: { $0.appId == wanted }) { return opened(wanted, apps, signedUp: signedUp) }
        if apps.count == 1 { return opened(apps[0].appId, apps, signedUp: signedUp) }
        if apps.count > 1 {
            return .pick(OpenAppPick(apps: apps) { appId in opened(appId, apps, signedUp: signedUp) })
        }
        return try await create(signedUp: signedUp)
    }

    /// No instance yet: the session, bound to this package's frontend, creates one itself.
    func create(signedUp: Bool) async throws -> OpenAppStep {
        guard let deployment else { return .noDeployment }
        let name = options.install.name ?? package
        let newOrg: JSONValue?
        switch options.install.newOrg {
        case .sameAsInstance: newOrg = ["name": .string(name)]
        case .named(let named): newOrg = ["name": .string(named)]
        case .none: newOrg = nil
        }
        var base: [String: JSONValue] = [
            "package": .string(package), "deployment": .string(deployment), "name": .string(name),
        ]
        if let initArgs = options.install.initArgs { base["initArgs"] = initArgs }
        var first = base
        if let org = options.install.org, !org.isEmpty {
            first["org"] = .string(org)
        } else if let newOrg {
            first["newOrg"] = newOrg
        }
        let withNewOrg = { (org: JSONValue) -> [String: JSONValue] in
            var body = base
            body["newOrg"] = org
            return body
        }
        do {
            do {
                return try await send(first, signedUp: signedUp)
            } catch let error as CalimeroError where error.status == 400 {
                switch error.code {
                // A standalone release makes an organization of its own: name none.
                case "STANDALONE_INSTANCE" where first["org"] != nil:
                    return try await send(newOrg.map(withNewOrg) ?? base, signedUp: signedUp)
                // In several organizations and none named: a new one for the instance.
                case "ORG_REQUIRED" where first == base:
                    return try await send(withNewOrg(["name": .string(name)]), signedUp: signedUp)
                // A release whose instances go into an organization the person is in: their only one.
                case "ORG_INSTANCE" where first["newOrg"] != nil:
                    return try await send(base, signedUp: signedUp)
                default:
                    throw error
                }
            }
        } catch let full as InstancesFull {
            return .full(full)
        }
    }

    /// `POST /apps` with `body`, then open the instance it created.
    private func send(_ body: [String: JSONValue], signedUp: Bool) async throws -> OpenAppStep {
        let made = try await client.post("apps", .object(body))
        guard let appId = made["appId"]?.stringValue else {
            throw AccountError.protocolViolation("POST /apps answers appId")
        }
        return opened(appId, try await client.listApps(package), signedUp: signedUp)
    }

    func signUp() async throws -> OpenAppStep {
        let ceremony = CalimeroClient.SignUpCeremony(
            invite: options.invite, origin: options.origin, deployment: deployment, admission: options.admission)
        let begin = try await client.signUpBegin(name: options.name, ceremony)
        let registration: RegistrationJSON
        do {
            registration = try await options.passkey.create(options: begin.options)
        } catch is PasskeyCancelled {
            return .cancelled(.signUp)
        }
        return try await finish(challengeId: begin.challengeId, registration: registration, ceremony)
    }

    /// `register/finish` with `ceremony`'s admission; ``AdmissionRequired``
    /// answers a retry with the same challenge and registration.
    private func finish(
        challengeId: String, registration: RegistrationJSON, _ ceremony: CalimeroClient.SignUpCeremony
    ) async throws -> OpenAppStep {
        do {
            _ = try await client.signUpFinish(
                options.passkey, challengeId: challengeId, registration: registration, ceremony)
        } catch let error as AdmissionRequired {
            return .needsAdmission(
                OpenAppAdmission(error: error, registration: registration) { admission in
                    var next = ceremony
                    if !admission.isEmpty { next.admission = admission }
                    return try await finish(challengeId: challengeId, registration: registration, next)
                })
        }
        return try await afterSignIn(signedUp: true)
    }
}
