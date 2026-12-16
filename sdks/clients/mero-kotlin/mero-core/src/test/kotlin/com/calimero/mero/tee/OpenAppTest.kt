package com.calimero.mero.tee

import com.calimero.mero.AdmissionRequired
import com.calimero.mero.AssertionJSON
import com.calimero.mero.CalimeroError
import com.calimero.mero.CalimeroSession
import com.calimero.mero.InstancesFull
import com.calimero.mero.LoginRequired
import com.calimero.mero.MemoryWorkspaceStore
import com.calimero.mero.OpenAppInstall
import com.calimero.mero.OpenAppNewOrg
import com.calimero.mero.OpenAppOptions
import com.calimero.mero.OpenAppStart
import com.calimero.mero.OpenAppStep
import com.calimero.mero.PasskeyCancelled
import com.calimero.mero.PasskeyProvider
import com.calimero.mero.PasskeySiteRefused
import com.calimero.mero.RegistrationJSON
import com.calimero.mero.SignUpOptions
import com.calimero.mero.errorFrom
import com.calimero.mero.withWorkspace
import com.calimero.mero.workspaceFromPath
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/**
 * [com.calimero.mero.CalimeroClient.openApp]: a person opens an app from a deployment and lands in
 * an instance, against stand-in nodes through the real sealed channel, with the routes and bodies
 * core's node takes (`GET /apps?package=`, `register/` begin and finish, `POST /apps`). The twin of mero-js's `open-app.test.ts`.
 * Synthetic data only.
 */
class OpenAppTest {
    private val session = CalimeroSession("acc-1", "tok", 9_000_000_000, "r")
    private val sessionJson = """{"accountId":"acc-1","sessionToken":"tok","expiresAt":9000000000,"refreshToken":"r"}"""
    private val challenge = """{"challengeId":"c-1","challenge":"AAEC","rpId":"localhost"}"""

    private fun json(
        status: Int,
        body: String,
    ) = Answer(status, listOf("content-type" to "application/json"), listOf(body))

    private fun refused(
        status: Int,
        code: String,
        message: String = "",
        details: String = "{}",
    ) = json(status, """{"status":$status,"error":"$code","message":"$message","details":$details}""")

    private fun app(
        appId: String,
        org: String = "org-$appId",
    ) = """{"appId":"$appId","name":"notes $appId","owner":"acc-1","org":"$org","bundle":"b","package":"$PKG","version":"1.0.0","deployment":"$DEPLOYMENT"}"""

    /** A passkey that counts its prompts; [cancelGet] dismisses the sign-in prompt. */
    private class Passkey(
        val cancelGet: Boolean = false,
    ) : PasskeyProvider {
        var creates = 0
        var gets = 0

        override suspend fun create(options: JsonObject): RegistrationJSON {
            creates += 1
            return RegistrationJSON("ao", "cd")
        }

        override suspend fun get(
            challenge: ByteArray,
            rpId: String,
            allowCredentials: List<String>?,
        ): AssertionJSON {
            gets += 1
            if (cancelGet) throw PasskeyCancelled()
            return AssertionJSON("cred", "ad", "cd", "sig")
        }
    }

    private class Node(
        val cluster: Cluster,
    ) {
        val requests get() = cluster.nodes[0].requests

        fun sent() = requests.map { "${it.first["method"]!!.jsonPrimitive.content} ${it.first["path"]!!.jsonPrimitive.content}" }

        fun bodies(path: String) = requests.filter { it.first["path"]!!.jsonPrimitive.content == path }.map { it.second }

        fun bodyOf(path: String) = bodies(path).map { Json.parseToJsonElement(it).jsonObject }
    }

    /** The node: every route answers as core does, unless [routes] overrides it. A known passkey signs in; the account reaches [apps]. */
    private fun serve(
        apps: () -> List<String>,
        routes: Map<String, (JsonObject) -> Answer> = emptyMap(),
    ): Node {
        val defaults: Map<String, (JsonObject) -> Answer> =
            mapOf(
                "POST /auth/passkey/login/begin" to { _ -> json(200, """{"challengeId":"l-1","options":$challenge}""") },
                "POST /auth/passkey/login/finish" to { _ -> json(200, sessionJson) },
                "POST /auth/passkey/register/begin" to { _ -> json(200, """{"challengeId":"r-1","options":{"challenge":"AAEC"}}""") },
                "POST /auth/passkey/register/finish" to { body ->
                    if (body.containsKey("confirm")) json(200, sessionJson) else refused(412, "CONFIRM_REQUIRED", "sign", challenge)
                },
                "GET /apps?package=$PKG" to { _ -> json(200, """{"items":[${apps().joinToString(",")}],"next":null}""") },
            )
        return Node(
            Cluster({ head, body ->
                val key = "${head["method"]!!.jsonPrimitive.content} ${head["path"]!!.jsonPrimitive.content}"
                val route = routes[key] ?: defaults[key]
                val parsed = if (body.isBlank()) JsonObject(emptyMap()) else Json.parseToJsonElement(body).jsonObject
                route?.invoke(parsed) ?: refused(404, "NOT_FOUND", key)
            }),
        )
    }

    private fun serve(
        vararg apps: String,
        routes: Map<String, (JsonObject) -> Answer> = emptyMap(),
    ) = serve({ apps.toList() }, routes)

    /** `GET /apps?package=` over two pages, [first] then [second] behind the cursor `c-2`. */
    private fun pages(
        first: String,
        second: String,
    ): Map<String, (JsonObject) -> Answer> =
        mapOf(
            "GET /apps?package=$PKG" to { _ -> json(200, """{"items":[$first],"next":"c-2"}""") },
            "GET /apps?package=$PKG&cursor=c-2" to { _ -> json(200, """{"items":[$second],"next":null}""") },
        )

    /** The node's answer to `POST /apps`. */
    private fun created(appId: String) = json(200, """{"appId":"$appId","group":7,"replicas":[1,2,3],"compute":false,"links":{}}""")

    private fun options(passkey: PasskeyProvider) = OpenAppOptions(passkey, PKG, deployment = DEPLOYMENT)

    /** `openApp` with a held session against [node]. */
    private suspend fun signedIn(
        node: Node,
        options: OpenAppOptions = options(Passkey()),
    ): OpenAppStep {
        val client = node.cluster.client()
        client.useSession(session)
        return client.openApp(options)
    }

    private fun body(
        name: String = PKG,
        extra: String = "",
    ) = Json.parseToJsonElement("""{"package":"$PKG","deployment":"$DEPLOYMENT","name":"$name"$extra}""")

    @Test
    fun `a known user with one instance signs in and lands in it`() =
        runBlocking {
            val node = serve(app("app-1"))
            val passkey = Passkey()
            val step = node.cluster.client().openApp(options(passkey))
            step as OpenAppStep.Open
            assertEquals("app-1", step.appId)
            assertEquals("notes app-1", step.app?.name)
            assertFalse(step.signedUp)
            assertEquals(listOf("POST /auth/passkey/login/begin", "POST /auth/passkey/login/finish", "GET /apps?package=$PKG"), node.sent())
            assertEquals(0, passkey.creates)
        }

    @Test
    fun `a new user - PASSKEY_UNKNOWN_HERE, then sign-up through the deployment, and the session creates the instance`() =
        runBlocking {
            var apps = listOf<String>()
            val node =
                serve(
                    { apps },
                    mapOf(
                        "POST /auth/passkey/login/finish" to { _ -> refused(401, "PASSKEY_UNKNOWN_HERE") },
                        "POST /apps" to { _ ->
                            apps = listOf(app("app-new"))
                            created("app-new")
                        },
                    ),
                )
            val step =
                node.cluster.client().openApp(
                    options(Passkey()).copy(
                        name = "Ana",
                        install = OpenAppInstall(name = "Notes", newOrg = OpenAppNewOrg.Named("Notes · Ana")),
                    ),
                )
            step as OpenAppStep.Open
            assertEquals("app-new", step.appId)
            assertEquals("notes app-new", step.app?.name)
            assertTrue(step.signedUp)
            assertEquals(
                listOf(
                    "POST /auth/passkey/login/begin",
                    "POST /auth/passkey/login/finish",
                    "POST /auth/passkey/register/begin",
                    "POST /auth/passkey/register/finish",
                    "POST /auth/passkey/register/finish",
                    "GET /apps?package=$PKG",
                    "POST /apps",
                    "GET /apps?package=$PKG",
                ),
                node.sent(),
            )
            // The sign-up names the deployment it came through, on both halves.
            assertEquals(listOf(Json.parseToJsonElement("""{"name":"Ana","deployment":"$DEPLOYMENT"}""")), node.bodyOf("/auth/passkey/register/begin"))
            assertEquals(
                Json.parseToJsonElement("""{"challengeId":"r-1","registration":{"attestationObject":"ao","clientDataJson":"cd"},"deployment":"$DEPLOYMENT"}"""),
                node.bodyOf("/auth/passkey/register/finish")[0],
            )
            assertEquals(listOf(body("Notes", ""","newOrg":{"name":"Notes · Ana"}""")), node.bodyOf("/apps"))
        }

    @Test
    fun `never goes through the consent page - a signed-in person with none gets an instance in a new organization`() =
        runBlocking {
            val node = serve(routes = mapOf("POST /apps" to { _ -> created("app-new") }))
            val step = signedIn(node)
            assertEquals(OpenAppStep.Open("app-new", null, false), step)
            assertEquals(listOf(body(extra = ""","newOrg":{"name":"$PKG"}""")), node.bodyOf("/apps"))
            assertFalse(node.sent().any { it.contains("/consent/") })
        }

    @Test
    fun `ORG_REQUIRED (several organizations, none named) asks again with a new organization`() =
        runBlocking {
            val node =
                serve(
                    routes =
                        mapOf(
                            "POST /apps" to { b -> if (b.containsKey("newOrg")) created("app-new") else refused(400, "ORG_REQUIRED") },
                        ),
                )
            val step = signedIn(node, options(Passkey()).copy(install = OpenAppInstall(name = "Notes", newOrg = OpenAppNewOrg.None)))
            assertEquals("app-new", (step as OpenAppStep.Open).appId)
            assertEquals(listOf(body("Notes"), body("Notes", ""","newOrg":{"name":"Notes"}""")), node.bodyOf("/apps"))
        }

    @Test
    fun `STANDALONE_INSTANCE (an organization named for a release that makes its own) asks again naming none`() =
        runBlocking {
            val node =
                serve(
                    routes =
                        mapOf(
                            "POST /apps" to { b -> if (b.containsKey("org")) refused(400, "STANDALONE_INSTANCE") else created("app-new") },
                        ),
                )
            val step = signedIn(node, options(Passkey()).copy(install = OpenAppInstall(name = "Notes", org = "org-team")))
            assertEquals("app-new", (step as OpenAppStep.Open).appId)
            assertEquals(
                listOf(body("Notes", ""","org":"org-team""""), body("Notes", ""","newOrg":{"name":"Notes"}""")),
                node.bodyOf("/apps"),
            )
        }

    @Test
    fun `ORG_INSTANCE (instances go into the person's organization) asks again without a new one`() =
        runBlocking {
            val node =
                serve(
                    routes =
                        mapOf(
                            "POST /apps" to { b -> if (b.containsKey("newOrg")) refused(400, "ORG_INSTANCE") else created("app-new") },
                        ),
                )
            val step = signedIn(node)
            assertEquals("app-new", (step as OpenAppStep.Open).appId)
            assertEquals(listOf(body(extra = ""","newOrg":{"name":"$PKG"}"""), body()), node.bodyOf("/apps"))
        }

    @Test
    fun `another refusal of POST apps reaches the caller, sent once`() =
        runBlocking {
            val node = serve(routes = mapOf("POST /apps" to { _ -> refused(400, "NOT_OFFERED") }))
            try {
                signedIn(node)
                fail("expected the refusal")
            } catch (e: CalimeroError) {
                assertEquals("NOT_OFFERED", e.code)
            }
            assertEquals(1, node.sent().count { it == "POST /apps" })
        }

    @Test
    fun `ADMISSION_REQUIRED answers NeedsAdmission, and retry finishes the same sign-up with the admission`() =
        runBlocking {
            val node =
                serve(
                    app("app-1"),
                    routes =
                        mapOf(
                            "POST /auth/passkey/register/finish" to { body ->
                                when {
                                    body["admission"]?.jsonPrimitive?.content != "adm-1" ->
                                        refused(403, "ADMISSION_REQUIRED", "this deployment needs an admission", """{"gate":"captcha"}""")
                                    body.containsKey("confirm") -> json(200, sessionJson)
                                    else -> refused(412, "CONFIRM_REQUIRED", "sign", challenge)
                                }
                            },
                        ),
                )
            val passkey = Passkey()
            val step = node.cluster.client().openApp(options(passkey).copy(start = OpenAppStart.SignUp))
            step as OpenAppStep.NeedsAdmission
            assertEquals(
                "captcha",
                step.error.details["gate"]!!
                    .jsonPrimitive.content,
            )
            assertEquals(RegistrationJSON("ao", "cd"), step.registration)

            val done = step.retry("adm-1")
            assertEquals("app-1", (done as OpenAppStep.Open).appId)
            assertTrue(done.signedUp)
            // One passkey made; the retry finishes its challenge with the admission.
            assertEquals(1, passkey.creates)
            assertEquals(
                listOf(Triple("r-1", null, false), Triple("r-1", "adm-1", false), Triple("r-1", "adm-1", true)),
                node.bodyOf("/auth/passkey/register/finish").map {
                    Triple(it["challengeId"]!!.jsonPrimitive.content, it["admission"]?.jsonPrimitive?.content, it.containsKey("confirm"))
                },
            )
            assertEquals(1, node.sent().count { it.endsWith("/register/begin") })
        }

    @Test
    fun `INSTANCES_FULL answers Full, and opens nothing`() =
        runBlocking {
            val node = serve(routes = mapOf("POST /apps" to { _ -> refused(409, "INSTANCES_FULL", "this deployment is full") }))
            val step = signedIn(node)
            assertTrue((step as OpenAppStep.Full).error is InstancesFull)
            assertEquals(1, node.sent().count { it == "POST /apps" })
        }

    @Test
    fun `several instances - offers a pick, and the choice is kept in the workspace store`() =
        runBlocking {
            // Two pages: the second is behind the first's `next`.
            val node = serve(routes = pages(app("app-1", "org-mine"), app("app-2", "org-team")))
            val store = MemoryWorkspaceStore()
            val step = node.cluster.client().openApp(options(Passkey()).copy(workspaceStore = store))
            assertEquals(listOf("GET /apps?package=$PKG", "GET /apps?package=$PKG&cursor=c-2"), node.sent().filter { it.startsWith("GET /apps") })
            step as OpenAppStep.Pick
            assertEquals(listOf("app-1" to "org-mine", "app-2" to "org-team"), step.apps.map { it.appId to it.org })
            assertEquals("app-2", (step.choose("app-2") as OpenAppStep.Open).appId)
            assertEquals("app-2", store.load(PKG))
            try {
                step.choose("app-9")
                fail("expected an id not offered to be refused")
            } catch (e: IllegalArgumentException) {
                assertTrue(e.message!!.contains("not one of"))
            }

            // The next launch opens the kept workspace, without a pick; a deep link's wins over it.
            assertEquals("app-2", (node.cluster.client().openApp(options(Passkey()).copy(workspaceStore = store)) as OpenAppStep.Open).appId)
            val linked = node.cluster.client().openApp(options(Passkey()).copy(workspaceStore = store, workspace = "app-1"))
            assertEquals("app-1", (linked as OpenAppStep.Open).appId)
            assertEquals("app-1", store.load(PKG))
        }

    @Test
    fun `a passkey held to another site is PasskeySiteRefused, with no retry and no sign-up`() =
        runBlocking {
            val node =
                serve(
                    app("app-1"),
                    routes = mapOf("POST /auth/passkey/login/finish" to { _ -> refused(401, "UNAUTHENTICATED", SITE) }),
                )
            val passkey = Passkey()
            try {
                node.cluster.client().openApp(options(passkey))
                fail("expected PasskeySiteRefused")
            } catch (e: PasskeySiteRefused) {
                assertFalse((e as CalimeroError) is LoginRequired)
                assertEquals(401, e.status)
            }
            assertEquals(listOf("POST /auth/passkey/login/begin", "POST /auth/passkey/login/finish"), node.sent())
            assertEquals(0, passkey.creates)
        }

    @Test
    fun `a site refusal of POST apps (403 ASSERTION_REFUSED) is thrown as PasskeySiteRefused, sent once`() =
        runBlocking {
            val node = serve(routes = mapOf("POST /apps" to { _ -> refused(403, "ASSERTION_REFUSED", SITE) }))
            try {
                signedIn(node)
                fail("expected PasskeySiteRefused")
            } catch (e: PasskeySiteRefused) {
                assertEquals(403, e.status)
                assertEquals("ASSERTION_REFUSED", e.code)
            }
            assertEquals(1, node.sent().count { it == "POST /apps" })
        }

    @Test
    fun `a held session refused for another site is not refreshed`() =
        runBlocking {
            val node = serve(routes = mapOf("GET /apps?package=$PKG" to { _ -> refused(401, "UNAUTHENTICATED", SITE) }))
            val client = node.cluster.client()
            client.useSession(session)
            try {
                client.openApp(options(Passkey()))
                fail("expected PasskeySiteRefused")
            } catch (_: PasskeySiteRefused) {
            }
            assertEquals(listOf("GET /apps?package=$PKG"), node.sent())
            assertEquals(session, client.session)
        }

    @Test
    fun `without a deployment - the sign-up sends what it always did, and no instance is created`() =
        runBlocking {
            val node = serve()
            val step = node.cluster.client().openApp(options(Passkey()).copy(deployment = null, start = OpenAppStart.SignUp, name = "Ana"))
            assertEquals(OpenAppStep.NoDeployment, step)
            assertEquals(listOf("""{"name":"Ana"}"""), node.bodies("/auth/passkey/register/begin"))
            assertEquals(setOf("challengeId", "registration"), node.bodyOf("/auth/passkey/register/finish")[0].keys)
            assertFalse(node.sent().contains("POST /apps"))

            // `signUp` itself, without a deployment: unchanged.
            node.requests.clear()
            node.cluster.client().signUp(Passkey(), "Ana", SignUpOptions(invite = "inv-1"))
            assertEquals(listOf("""{"name":"Ana","invite":"inv-1"}"""), node.bodies("/auth/passkey/register/begin"))
            assertEquals(setOf("challengeId", "registration", "invite"), node.bodyOf("/auth/passkey/register/finish")[0].keys)
        }

    @Test
    fun `a dismissed passkey prompt is cancelled, not a sign-up`() =
        runBlocking {
            val node = serve()
            val step = node.cluster.client().openApp(options(Passkey(cancelGet = true)))
            assertEquals(OpenAppStep.Cancelled(OpenAppStart.SignIn), step)
            assertFalse(node.sent().contains("POST /auth/passkey/register/begin"))
        }

    @Test
    fun `workspaces lists the package's instances with each organization's name where the session reads it`() =
        runBlocking {
            val node =
                serve(
                    routes =
                        pages(app("app-1", "org-mine"), app("app-2", "org-team")) +
                            mapOf(
                                "GET /orgs/org-mine?limit=1" to { _ -> json(200, """{"orgId":"org-mine","name":"Notes · Ana"}""") },
                                "GET /orgs/org-team?limit=1" to { _ -> refused(403, "FORBIDDEN", "no") },
                            ),
                )
            val client = node.cluster.client()
            client.useSession(session)
            val list = client.workspaces(PKG, orgNames = true)
            assertEquals(
                listOf(listOf("app-1", "notes app-1", "org-mine", "Notes · Ana"), listOf("app-2", "notes app-2", "org-team", null)),
                list.map { listOf(it.appId, it.name, it.org, it.orgName) },
            )
            assertEquals(DEPLOYMENT, list[0].deployment)
            // Without orgNames, no organization is read.
            node.requests.clear()
            assertNull(client.workspaces(PKG).first().orgName)
            assertEquals(listOf("GET /apps?package=$PKG", "GET /apps?package=$PKG&cursor=c-2"), node.sent())
        }

    @Test
    fun `errorFrom types the site refusal, admissions and a full deployment, and leaves other refusals as they were`() {
        fun body(
            status: Int,
            code: String,
            message: String,
        ) = Json.parseToJsonElement("""{"status":$status,"error":"$code","message":"$message"}""")
        assertTrue(errorFrom(403, body(403, "ASSERTION_REFUSED", SITE)) is PasskeySiteRefused)
        assertTrue(errorFrom(401, body(401, "UNAUTHENTICATED", SITE)) is PasskeySiteRefused)
        val other = errorFrom(403, body(403, "ASSERTION_REFUSED", "signature mismatch"))
        assertFalse(other is PasskeySiteRefused)
        assertEquals("ASSERTION_REFUSED", other.code)
        assertTrue(errorFrom(401, body(401, "UNAUTHENTICATED", "expired")) is LoginRequired)
        assertTrue(errorFrom(403, body(403, "ADMISSION_REQUIRED", "")) is AdmissionRequired)
        assertTrue(errorFrom(409, body(409, "INSTANCES_FULL", "")) is InstancesFull)
    }

    @Test
    fun `reads and sets the workspace a path keeps`() {
        assertEquals("app-1", workspaceFromPath("/1.0.0/w/app-1"))
        assertEquals("app-1", workspaceFromPath("/1.0.0/w/app-1/notes/3"))
        assertEquals("a b+c", workspaceFromPath("/w/a%20b+c"))
        assertNull(workspaceFromPath("/1.0.0/"))
        assertNull(workspaceFromPath("/w/%E0%A4%A"))
        assertEquals("/1.0.0/w/app-1", withWorkspace("/1.0.0/", "app-1"))
        assertEquals("/1.0.0/w/app-2", withWorkspace("/1.0.0/w/app-1", "app-2"))
        assertEquals("/w/a%20b", withWorkspace("/", "a b"))
        assertEquals("/w/a%2Fb!~*'()%24", withWorkspace("", "a/b!~*'()$"))
    }

    private companion object {
        const val PKG = "com.example.notes"
        const val DEPLOYMENT = "dep-1"
        const val SITE = "this passkey was registered for another site"
    }
}
