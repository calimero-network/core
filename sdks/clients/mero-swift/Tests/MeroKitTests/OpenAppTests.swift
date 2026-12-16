import Foundation
import MeroKitTestSupport
import XCTest

@testable import MeroKit

/// ``CalimeroClient/openApp(_:)``: a person opens an app from a deployment
/// and lands in an instance, against a ``FakeCloudNode`` through the real
/// sealed channel, with the routes and bodies core's node takes
/// (`GET /apps?package=`, `register/*`, `POST /apps`). Port of mero-js
/// `client/open-app.test.ts`. Synthetic data only.
final class OpenAppTests: XCTestCase {
    private static let pkg = "com.example.notes"
    private static let deployment = "dep-1"
    private static let session: JSONValue = [
        "accountId": "acc-1", "sessionToken": "tok", "expiresAt": 9_000_000_000, "refreshToken": "r",
    ]
    private static let challenge: JSONValue = [
        "challengeId": "c-1", "challenge": .string(b64url(Data(repeating: 9, count: 32))), "rpId": "localhost",
    ]

    override func tearDown() {
        MockURLProtocol.reset()
        super.tearDown()
    }

    private static func app(_ appId: String, org: String? = nil) -> JSONValue {
        [
            "appId": .string(appId), "name": .string("notes \(appId)"), "owner": "acc-1",
            "org": .string(org ?? "org-\(appId)"), "bundle": "b", "package": .string(pkg), "version": "1.0.0",
            "deployment": .string(deployment),
        ]
    }

    typealias Route = @Sendable (FakeCloudRequest) -> FakeCloudAnswer

    /// The node: every route answers as core does, unless `routes` overrides
    /// it. A known passkey signs in; the account reaches `apps`.
    @discardableResult
    private func serve(_ apps: Box<[JSONValue]>, _ routes: [String: Route] = [:]) -> FakeCloudNode {
        let defaults: [String: Route] = [
            "POST /auth/passkey/login/begin": { _ in
                .json([
                    "challengeId": "l-1",
                    "options": ["challenge": .string(b64url(Data(repeating: 9, count: 32))), "rpId": "localhost"],
                ])
            },
            "POST /auth/passkey/login/finish": { _ in .json(Self.session) },
            "POST /auth/passkey/register/begin": { _ in
                .json([
                    "challengeId": "r-1",
                    "options": [
                        "challenge": .string(b64url(Data(repeating: 7, count: 32))),
                        "rp": ["id": "localhost", "name": "x"],
                        "user": ["id": .string(b64url(Data([1, 2, 3]))), "name": "ana", "displayName": "ana"],
                    ],
                ])
            },
            "POST /auth/passkey/register/finish": { request in
                request.json?["confirm"] != nil
                    ? .json(Self.session)
                    : .error(412, "CONFIRM_REQUIRED", message: "sign", details: Self.challenge)
            },
            "GET /apps?package=\(Self.pkg)": { _ in .json(["items": .array(apps.get), "next": .null]) },
        ]
        let node = FakeCloudNode { request in
            let key = "\(request.method) \(request.path)"
            guard let route = routes[key] ?? defaults[key] else { return .error(404, "NOT_FOUND", message: key) }
            return route(request)
        }
        node.install()
        return node
    }

    /// The node's answer to `POST /apps`.
    private static func created(_ appId: String) -> FakeCloudAnswer {
        .json(["appId": .string(appId), "group": 7, "replicas": [1, 2, 3], "compute": false, "links": [:]])
    }

    /// `POST /apps` refused `status` `code`.
    private static func refused(_ status: Int, _ code: String) -> FakeCloudAnswer {
        .error(status, code, message: "refused")
    }

    private func client() -> CalimeroClient {
        CalimeroClient(
            CalimeroClientOptions(
                baseUrl: "https://node.test", policy: CloudPolicy(allowMock: true),
                session: MockURLProtocol.makeSession(), retry: CloudRetryOptions(retries: 0)),
            sleep: { _ in })
    }

    private func options(
        _ passkey: any PasskeyProvider, deployment: String? = deployment, start: OpenAppStart = .signIn,
        name: String = "", install: OpenAppInstall = OpenAppInstall(), workspace: String? = nil,
        workspaceStore: (any WorkspaceStore)? = nil
    ) -> OpenAppOptions {
        OpenAppOptions(
            passkey: passkey, package: Self.pkg, deployment: deployment, start: start, name: name, install: install,
            workspace: workspace, workspaceStore: workspaceStore)
    }

    /// A client holding a session.
    private func signedIn() async throws -> CalimeroClient {
        let cloud = client()
        await cloud.useSession(try Self.heldSession())
        return cloud
    }

    private static func sent(_ node: FakeCloudNode) -> [String] { node.requests.map { "\($0.method) \($0.path)" } }

    private static func bodies(_ node: FakeCloudNode, _ path: String) -> [JSONValue] {
        node.requests.filter { $0.path == path }.compactMap(\.json)
    }

    private static func keys(_ value: JSONValue?) -> [String] { (value?.objectValue?.keys).map { $0.sorted() } ?? [] }

    private static func heldSession() throws -> CalimeroSession {
        try MeroJSON.decode(CalimeroSession.self, from: CanonicalJSON.data(session))
    }

    private func thrown(_ body: () async throws -> Any) async -> Error? {
        do {
            _ = try await body()
            XCTFail("expected an error")
            return nil
        } catch {
            return error
        }
    }

    func testAKnownUserWithOneInstanceSignsInAndLandsInIt() async throws {
        let node = serve(Box([Self.app("app-1")]))
        let passkey = CountingPasskey()
        let store = MemoryWorkspaceStore()
        let step = try await client().openApp(options(passkey, workspaceStore: store))
        guard case .open(let appId, let app, let signedUp) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(appId, "app-1")
        XCTAssertEqual(app?.name, "notes app-1")
        XCTAssertFalse(signedUp)
        XCTAssertEqual(
            Self.sent(node),
            ["POST /auth/passkey/login/begin", "POST /auth/passkey/login/finish", "GET /apps?package=\(Self.pkg)"])
        XCTAssertEqual(passkey.creates, 0)
        XCTAssertEqual(store.load(Self.pkg), "app-1")
    }

    func testANewUserSignsUpThroughTheDeploymentAndTheSessionCreatesTheInstance() async throws {
        let apps = Box<[JSONValue]>([])
        let node = serve(
            apps,
            [
                "POST /auth/passkey/login/finish": { _ in .error(401, "PASSKEY_UNKNOWN_HERE") },
                "POST /apps": { _ in
                    apps.update { $0 = [Self.app("app-new")] }
                    return Self.created("app-new")
                },
            ])
        let step = try await client().openApp(
            options(
                CountingPasskey(), name: "Ana", install: OpenAppInstall(name: "Notes", newOrg: .named("Notes · Ana"))))
        guard case .open(let appId, let app, let signedUp) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(appId, "app-new")
        XCTAssertEqual(app?.name, "notes app-new")
        XCTAssertTrue(signedUp)
        XCTAssertEqual(
            Self.sent(node),
            [
                "POST /auth/passkey/login/begin", "POST /auth/passkey/login/finish",
                "POST /auth/passkey/register/begin", "POST /auth/passkey/register/finish",
                "POST /auth/passkey/register/finish", "GET /apps?package=\(Self.pkg)", "POST /apps",
                "GET /apps?package=\(Self.pkg)",
            ])
        // The sign-up names the deployment it came through, on both halves.
        XCTAssertEqual(
            Self.bodies(node, "/auth/passkey/register/begin"),
            [["name": "Ana", "deployment": .string(Self.deployment)]])
        let finish = Self.bodies(node, "/auth/passkey/register/finish").first
        XCTAssertEqual(Self.keys(finish), ["challengeId", "deployment", "registration"])
        XCTAssertEqual(finish?["challengeId"], "r-1")
        XCTAssertEqual(finish?["deployment"], .string(Self.deployment))
        XCTAssertEqual(Self.keys(finish?["registration"]), ["attestationObject", "clientDataJson"])
        XCTAssertEqual(
            Self.bodies(node, "/apps"),
            [
                [
                    "package": .string(Self.pkg), "deployment": .string(Self.deployment), "name": "Notes",
                    "newOrg": ["name": "Notes · Ana"],
                ]
            ])
    }

    func testNeverGoesThroughTheConsentPage() async throws {
        let node = serve(Box([]), ["POST /apps": { _ in Self.created("app-new") }])
        let step = try await signedIn().openApp(options(CountingPasskey()))
        guard case .open(let appId, _, let signedUp) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(appId, "app-new")
        XCTAssertFalse(signedUp)
        XCTAssertEqual(
            Self.bodies(node, "/apps"),
            [
                [
                    "package": .string(Self.pkg), "deployment": .string(Self.deployment), "name": .string(Self.pkg),
                    "newOrg": ["name": .string(Self.pkg)],
                ]
            ])
        XCTAssertFalse(Self.sent(node).contains { $0.contains("/consent/") })
    }

    func testOrgRequiredAsksAgainWithANewOrganization() async throws {
        let node = serve(
            Box([]),
            [
                "POST /apps": { request in
                    request.json?["newOrg"] != nil ? Self.created("app-new") : Self.refused(400, "ORG_REQUIRED")
                }
            ])
        let step = try await signedIn().openApp(
            options(CountingPasskey(), install: OpenAppInstall(name: "Notes", newOrg: .none)))
        guard case .open(let appId, _, _) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(appId, "app-new")
        let base: [String: JSONValue] = [
            "package": .string(Self.pkg), "deployment": .string(Self.deployment), "name": "Notes",
        ]
        var withOrg = base
        withOrg["newOrg"] = ["name": "Notes"]
        XCTAssertEqual(Self.bodies(node, "/apps"), [.object(base), .object(withOrg)])
    }

    func testStandaloneInstanceAsksAgainNamingNoOrganization() async throws {
        let node = serve(
            Box([]),
            [
                "POST /apps": { request in
                    request.json?["org"] != nil ? Self.refused(400, "STANDALONE_INSTANCE") : Self.created("app-new")
                }
            ])
        let step = try await signedIn().openApp(
            options(CountingPasskey(), install: OpenAppInstall(name: "Notes", org: "org-team")))
        guard case .open(let appId, _, _) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(appId, "app-new")
        let base: [String: JSONValue] = [
            "package": .string(Self.pkg), "deployment": .string(Self.deployment), "name": "Notes",
        ]
        var named = base
        named["org"] = "org-team"
        var withOrg = base
        withOrg["newOrg"] = ["name": "Notes"]
        XCTAssertEqual(Self.bodies(node, "/apps"), [.object(named), .object(withOrg)])
    }

    func testOrgInstanceAsksAgainWithoutANewOrganization() async throws {
        let node = serve(
            Box([]),
            [
                "POST /apps": { request in
                    request.json?["newOrg"] != nil ? Self.refused(400, "ORG_INSTANCE") : Self.created("app-new")
                }
            ])
        let step = try await signedIn().openApp(options(CountingPasskey()))
        guard case .open(let appId, _, _) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(appId, "app-new")
        XCTAssertEqual(
            Self.bodies(node, "/apps").map { Self.keys($0) },
            [
                ["deployment", "name", "newOrg", "package"], ["deployment", "name", "package"],
            ])
    }

    func testAnotherRefusalOfTheCreateReachesTheCallerSentOnce() async throws {
        let node = serve(Box([]), ["POST /apps": { _ in Self.refused(400, "NOT_OFFERED") }])
        let cloud = try await signedIn()
        let error = await thrown { try await cloud.openApp(self.options(CountingPasskey())) }
        XCTAssertEqual((error as? CalimeroError)?.code, "NOT_OFFERED", "\(String(describing: error))")
        XCTAssertEqual(Self.sent(node).filter { $0 == "POST /apps" }.count, 1)
    }

    func testAdmissionRequiredAnswersNeedsAdmissionAndRetryFinishesTheSameSignUp() async throws {
        let node = serve(
            Box([Self.app("app-1")]),
            [
                "POST /auth/passkey/register/finish": { request in
                    guard request.json?["admission"] == "adm-1" else {
                        return .error(
                            403, "ADMISSION_REQUIRED", message: "this deployment needs an admission",
                            details: ["gate": "captcha"])
                    }
                    return request.json?["confirm"] != nil
                        ? .json(Self.session)
                        : .error(412, "CONFIRM_REQUIRED", message: "sign", details: Self.challenge)
                }
            ])
        let passkey = CountingPasskey()
        let step = try await client().openApp(options(passkey, start: .signUp))
        guard case .needsAdmission(let admission) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(admission.error.details, ["gate": "captcha"])
        XCTAssertEqual(admission.registration, passkey.lastRegistration)

        let done = try await admission.retry("adm-1")
        guard case .open(let appId, _, let signedUp) = done else { return XCTFail("\(done)") }
        XCTAssertEqual(appId, "app-1")
        XCTAssertTrue(signedUp)
        // One passkey made; the retry finishes its challenge with the admission.
        XCTAssertEqual(passkey.creates, 1)
        let finishes = Self.bodies(node, "/auth/passkey/register/finish").map {
            [$0["challengeId"] ?? .null, $0["admission"] ?? .null, .bool($0["confirm"] != nil)]
        }
        XCTAssertEqual(finishes, [["r-1", .null, false], ["r-1", "adm-1", false], ["r-1", "adm-1", true]])
        XCTAssertEqual(Self.sent(node).filter { $0.hasSuffix("/register/begin") }.count, 1)
    }

    func testInstancesFullAnswersFullAndOpensNothing() async throws {
        let node = serve(
            Box([]), ["POST /apps": { _ in .error(409, "INSTANCES_FULL", message: "this deployment is full") }])
        let step = try await signedIn().openApp(options(CountingPasskey()))
        guard case .full(let error) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(error.code, "INSTANCES_FULL")
        XCTAssertEqual(Self.sent(node).filter { $0 == "POST /apps" }.count, 1)
    }

    func testSeveralInstancesOfferAPickAndTheChoiceIsKept() async throws {
        // Two pages: the second is behind the first's `next`.
        let node = serve(
            Box([]),
            [
                "GET /apps?package=\(Self.pkg)": { _ in
                    .json(["items": [Self.app("app-1", org: "org-mine")], "next": "c-2"])
                },
                "GET /apps?package=\(Self.pkg)&cursor=c-2": { _ in
                    .json(["items": [Self.app("app-2", org: "org-team")], "next": .null])
                },
            ])
        let store = MemoryWorkspaceStore()
        let step = try await client().openApp(options(CountingPasskey(), workspaceStore: store))
        XCTAssertEqual(
            Self.sent(node).filter { $0.hasPrefix("GET /apps") },
            ["GET /apps?package=\(Self.pkg)", "GET /apps?package=\(Self.pkg)&cursor=c-2"])
        guard case .pick(let pick) = step else { return XCTFail("\(step)") }
        XCTAssertEqual(pick.apps.map(\.appId), ["app-1", "app-2"])
        XCTAssertEqual(pick.apps.map(\.org), ["org-mine", "org-team"])
        guard case .open(let appId, _, _) = try pick.choose("app-2") else { return XCTFail("not open") }
        XCTAssertEqual(appId, "app-2")
        XCTAssertEqual(store.load(Self.pkg), "app-2")
        XCTAssertThrowsError(try pick.choose("app-9")) {
            XCTAssertTrue("\($0)".contains("not one of the instances offered"))
        }

        // The next launch opens the kept workspace without a pick, and a deep link's wins.
        guard
            case .open(let again, _, _) = try await client().openApp(options(CountingPasskey(), workspaceStore: store))
        else { return XCTFail("not open") }
        XCTAssertEqual(again, "app-2")
        guard
            case .open(let linked, _, _) = try await client().openApp(
                options(CountingPasskey(), workspace: "app-1", workspaceStore: store))
        else { return XCTFail("not open") }
        XCTAssertEqual(linked, "app-1")
    }

    func testAPasskeyHeldToAnotherSiteIsThrownWithNoRetryAndNoSignUp() async throws {
        let node = serve(
            Box([Self.app("app-1")]),
            [
                "POST /auth/passkey/login/finish": { _ in
                    .error(401, "UNAUTHENTICATED", message: "this passkey was registered for another site")
                }
            ])
        let passkey = CountingPasskey()
        let cloud = client()
        let error = await thrown { try await cloud.openApp(self.options(passkey)) }
        XCTAssertTrue(error is PasskeySiteRefused, "\(String(describing: error))")
        XCTAssertFalse(error is LoginRequired)
        XCTAssertEqual(Self.sent(node), ["POST /auth/passkey/login/begin", "POST /auth/passkey/login/finish"])
        XCTAssertEqual(passkey.creates, 0)
    }

    func testASiteRefusalOfTheCreateIsThrownAsPasskeySiteRefusedAndSentOnce() async throws {
        let node = serve(
            Box([]),
            [
                "POST /apps": { _ in
                    .error(403, "ASSERTION_REFUSED", message: "this passkey was registered for another site")
                }
            ])
        let cloud = try await signedIn()
        let error = await thrown { try await cloud.openApp(self.options(CountingPasskey())) }
        let refused = try XCTUnwrap(error as? PasskeySiteRefused, "\(String(describing: error))")
        XCTAssertEqual(refused.status, 403)
        XCTAssertEqual(refused.code, "ASSERTION_REFUSED")
        XCTAssertEqual(Self.sent(node).filter { $0 == "POST /apps" }.count, 1)
    }

    func testAHeldSessionIsNotRefreshedForASiteRefusal() async throws {
        let node = serve(
            Box([]),
            [
                "GET /apps?package=\(Self.pkg)": { _ in
                    .error(401, "UNAUTHENTICATED", message: "this passkey was registered for another site")
                },
                "POST /auth/refresh": { _ in .json(Self.session) },
            ])
        let cloud = client()
        await cloud.useSession(try Self.heldSession())
        let error = await thrown { try await cloud.openApp(self.options(CountingPasskey())) }
        XCTAssertTrue(error is PasskeySiteRefused, "\(String(describing: error))")
        XCTAssertEqual(Self.sent(node), ["GET /apps?package=\(Self.pkg)"])
    }

    func testWithoutADeploymentTheSignUpSendsWhatItAlwaysDidAndNothingIsCreated() async throws {
        let node = serve(Box([]))
        let step = try await client().openApp(options(CountingPasskey(), deployment: nil, start: .signUp, name: "Ana"))
        guard case .noDeployment = step else { return XCTFail("\(step)") }
        XCTAssertEqual(Self.bodies(node, "/auth/passkey/register/begin"), [["name": "Ana"]])
        XCTAssertEqual(
            Self.keys(Self.bodies(node, "/auth/passkey/register/finish").first), ["challengeId", "registration"])
        XCTAssertFalse(Self.sent(node).contains("POST /apps"))

        // `signUp` itself, without a deployment: unchanged.
        let plain = serve(Box([]))
        try await client().signUp(SoftPasskey(), name: "Ana", invite: "inv-1")
        XCTAssertEqual(Self.bodies(plain, "/auth/passkey/register/begin"), [["name": "Ana", "invite": "inv-1"]])
        XCTAssertEqual(
            Self.keys(Self.bodies(plain, "/auth/passkey/register/finish").first),
            ["challengeId", "invite", "registration"])
    }

    func testADismissedPasskeyPromptIsCancelledNotASignUp() async throws {
        let node = serve(Box([]))
        let step = try await client().openApp(options(CountingPasskey(dismiss: true)))
        guard case .cancelled(.signIn) = step else { return XCTFail("\(step)") }
        XCTAssertFalse(Self.sent(node).contains("POST /auth/passkey/register/begin"))

        let signUp = try await client().openApp(options(CountingPasskey(dismiss: true), start: .signUp))
        guard case .cancelled(.signUp) = signUp else { return XCTFail("\(signUp)") }
    }

    func testWorkspacesNameEachOrganizationTheSessionReads() async throws {
        let node = serve(
            Box([]),
            [
                "GET /apps?package=\(Self.pkg)": { _ in
                    .json([
                        "items": [Self.app("app-1", org: "org-mine"), Self.app("app-2", org: "org-team")],
                        "next": "c-2",
                    ])
                },
                "GET /apps?package=\(Self.pkg)&cursor=c-2": { _ in
                    .json(["items": [Self.app("app-3", org: "org-mine")], "next": .null])
                },
                "GET /orgs/org-mine?limit=1": { _ in .json(["orgId": "org-mine", "name": "Notes · Ana"]) },
                "GET /orgs/org-team?limit=1": { _ in .error(403, "FORBIDDEN", message: "no") },
            ])
        let cloud = client()
        await cloud.useSession(try Self.heldSession())
        let list = try await cloud.workspaces(Self.pkg, orgNames: true)
        XCTAssertEqual(list.map(\.appId), ["app-1", "app-2", "app-3"])
        XCTAssertEqual(list.map(\.name), ["notes app-1", "notes app-2", "notes app-3"])
        XCTAssertEqual(list.map(\.org), ["org-mine", "org-team", "org-mine"])
        XCTAssertEqual(list.map(\.orgName), ["Notes · Ana", nil, "Notes · Ana"])
        XCTAssertEqual(list.map(\.deployment), [Self.deployment, Self.deployment, Self.deployment])
        // One read per organization.
        XCTAssertEqual(Self.sent(node).filter { $0.hasPrefix("GET /orgs/") }.count, 2)

        let plain = try await cloud.workspaces(Self.pkg)
        XCTAssertEqual(plain.map(\.orgName), [nil, nil, nil])
    }

    func testWorkspacePaths() {
        XCTAssertEqual(workspaceFromPath("/1.0.0/w/app-1"), "app-1")
        XCTAssertEqual(workspaceFromPath("/1.0.0/w/app-1/notes/3"), "app-1")
        XCTAssertEqual(workspaceFromPath("/w/a%20b"), "a b")
        XCTAssertNil(workspaceFromPath("/1.0.0/"))
        XCTAssertNil(workspaceFromPath("/w/%E0%A4%A"))
        XCTAssertEqual(withWorkspace("/1.0.0/", appId: "app-1"), "/1.0.0/w/app-1")
        XCTAssertEqual(withWorkspace("/1.0.0/w/app-1", appId: "app-2"), "/1.0.0/w/app-2")
        XCTAssertEqual(withWorkspace("/", appId: "a b"), "/w/a%20b")
        XCTAssertEqual(withWorkspace("/x/w/a/y", appId: "$1&/"), "/x/w/%241%26%2F/y")
    }

    func testTheWorkspaceStoresKeepOneIdPerPackage() {
        let suite = "mero-open-app-tests-\(UUID().uuidString)"
        defer { UserDefaults().removePersistentDomain(forName: suite) }
        let stores: [any WorkspaceStore] = [MemoryWorkspaceStore(), UserDefaultsWorkspaceStore(suiteName: suite)]
        for store in stores {
            store.save(Self.pkg, appId: "app-1")
            store.save("com.example.other", appId: "app-9")
            XCTAssertEqual(store.load(Self.pkg), "app-1")
            store.clear(Self.pkg)
            XCTAssertNil(store.load(Self.pkg))
            XCTAssertEqual(store.load("com.example.other"), "app-9")
        }
        XCTAssertEqual(UserDefaults(suiteName: suite)?.string(forKey: "calimero.workspace.com.example.other"), "app-9")
    }

    func testErrorFromTypesTheSiteRefusalAdmissionsAndAFullDeployment() {
        let site = "this passkey was registered for another site"
        XCTAssertTrue(
            errorFrom(status: 403, body: ["status": 403, "error": "ASSERTION_REFUSED", "message": .string(site)])
                is PasskeySiteRefused
        )
        let signIn = errorFrom(
            status: 401, body: ["status": 401, "error": "UNAUTHENTICATED", "message": .string(site)])
        XCTAssertTrue(signIn is PasskeySiteRefused)
        XCTAssertFalse(signIn is LoginRequired)
        XCTAssertEqual(signIn.status, 401)
        let other = errorFrom(
            status: 403, body: ["status": 403, "error": "ASSERTION_REFUSED", "message": "signature mismatch"])
        XCTAssertFalse(other is PasskeySiteRefused)
        XCTAssertEqual(other.code, "ASSERTION_REFUSED")
        XCTAssertTrue(
            errorFrom(status: 401, body: ["status": 401, "error": "UNAUTHENTICATED", "message": "expired"])
                is LoginRequired)
        XCTAssertTrue(
            errorFrom(status: 403, body: ["status": 403, "error": "ADMISSION_REQUIRED", "message": ""])
                is AdmissionRequired)
        XCTAssertTrue(
            errorFrom(status: 409, body: ["status": 409, "error": "INSTANCES_FULL", "message": ""]) is InstancesFull)
    }
}

/// A ``SoftPasskey`` that counts what it made, or dismisses every prompt.
private final class CountingPasskey: PasskeyProvider, @unchecked Sendable {
    private let soft = SoftPasskey()
    private let dismiss: Bool
    private let made = Box<[RegistrationJSON]>([])

    init(dismiss: Bool = false) { self.dismiss = dismiss }

    var creates: Int { made.get.count }
    var lastRegistration: RegistrationJSON? { made.get.last }

    func create(options: JSONValue) async throws -> RegistrationJSON {
        if dismiss { throw PasskeyCancelled() }
        let registration = try await soft.create(options: options)
        made.update { $0.append(registration) }
        return registration
    }

    func get(challenge: Data, rpId: String, allowCredentials: [String]?) async throws -> AssertionJSON {
        if dismiss { throw PasskeyCancelled() }
        return try await soft.get(challenge: challenge, rpId: rpId, allowCredentials: allowCredentials)
    }
}
