package com.calimero.mero

import com.calimero.mero.storage.SessionStore
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.io.ByteArrayOutputStream

/*
 * Opening an app from a deployment in one call (== mero-js `openApp`, `client/open-app.ts`): a
 * stranger makes a passkey and lands in an instance of their own; a returning person lands in
 * theirs, or picks one of several.
 *
 * [CalimeroClient.openApp] renders nothing. Each call answers the step the app shows next
 * ([OpenAppStep]). A native app has no page path: the workspace it opened is kept in a
 * [WorkspaceStore] (and may come from a deep link, [OpenAppOptions.workspace]). A person with no
 * instance gets one the session creates itself: a session opened on the package's frontend creates
 * instances of that package, and the consent page would refuse a passkey made on the app's page.
 *
 * Core's shapes: `GET /apps?package=` (every page) and `POST /apps` with
 * `{ package, deployment, name, newOrg }` (`AppCreated`). See
 * [Sessions and authority](https://calimero-network.github.io/core/protocol/sessions-and-authority/)
 * and [Registered origins](https://calimero-network.github.io/core/protocol/identities/#registered-origins).
 */

/** How [CalimeroClient.openApp] starts without a session. */
enum class OpenAppStart {
    /** Try the passkey, and sign up when the cluster does not know it ([PasskeyUnknownHere]): a "Sign in" button. */
    SignIn,

    /** Make a passkey at once: "Get started". */
    SignUp,
}

/** The organization made with a new instance ([OpenAppInstall.newOrg]). */
sealed interface OpenAppNewOrg {
    /** One named as the instance (the default). */
    data object SameAsInstance : OpenAppNewOrg

    /** One named [name]. */
    data class Named(
        val name: String,
    ) : OpenAppNewOrg

    /** None: the person's only organization, or a new one when they are in none. */
    data object None : OpenAppNewOrg
}

/** The instance created for a person who has none, `POST /apps` ([OpenAppOptions.install]). */
data class OpenAppInstall(
    /** The instance's name; null: the package. */
    val name: String? = null,
    /** The organization made with it. */
    val newOrg: OpenAppNewOrg = OpenAppNewOrg.SameAsInstance,
    /** An organization the person is in, to put the instance in instead of a new one. */
    val org: String? = null,
    /** `init` arguments for the new instance. */
    val initArgs: JsonElement? = null,
)

/** How [CalimeroClient.openApp] runs (== mero-js `OpenAppOptions`). */
data class OpenAppOptions(
    /** The person's passkeys (mero-compose's `PlatformPasskey`). */
    val passkey: PasskeyProvider,
    /** The package the app is the frontend of. */
    val packageName: String,
    /**
     * The deployment new instances are created from, and the sign-up comes through. Without one a
     * person with no instance gets [OpenAppStep.NoDeployment].
     */
    val deployment: String? = null,
    /** How to start without a session. */
    val start: OpenAppStart = OpenAppStart.SignIn,
    /** The account's name, for a sign-up. */
    val name: String = "",
    /** An invite token for the sign-up, where the cluster's policy asks for one. */
    val invite: String? = null,
    /** The admission a gate signed, when it is known before the sign-up ([AdmissionRequired]). */
    val admission: String? = null,
    /** The web origin the ceremonies name ([SignInOptions.origin]); a native app leaves it null. */
    val origin: String? = null,
    /** The instance created for a person who has none. */
    val install: OpenAppInstall = OpenAppInstall(),
    /** The workspace (an instance's app id) to open when the person has it: from a deep link. */
    val workspace: String? = null,
    /** Where the opened workspace is kept, and read back when [workspace] is null. */
    val workspaceStore: WorkspaceStore? = null,
)

/** What the app shows next, as [CalimeroClient.openApp] answers it (== mero-js `OpenAppStep`). */
sealed interface OpenAppStep {
    /** Show instance [appId] ([app] as `GET /apps` listed it, when it did); [signedUp]: this run made the account. */
    data class Open(
        val appId: String,
        val app: AppInfo?,
        val signedUp: Boolean,
    ) : OpenAppStep

    /**
     * Several instances: show a picker; [choose] opens one (an [Open], kept in the
     * [WorkspaceStore]) and throws [IllegalArgumentException] for an id not in [apps].
     */
    class Pick(
        val apps: List<AppInfo>,
        val choose: (String) -> OpenAppStep,
    ) : OpenAppStep

    /**
     * The deployment takes new accounts only with a gate's admission, bound to the new passkey
     * ([registration]): run the gate's step, then [retry] with its admission. Nothing was made; the
     * retry finishes the same sign-up (no new passkey).
     */
    class NeedsAdmission(
        val error: AdmissionRequired,
        val registration: RegistrationJSON,
        val retry: suspend (String) -> OpenAppStep,
    ) : OpenAppStep

    /** The deployment holds as many instances as it may now: "full, try again later". */
    data class Full(
        val error: InstancesFull,
    ) : OpenAppStep

    /** The person dismissed the passkey prompt ([PasskeyCancelled]) at [step]. */
    data class Cancelled(
        val step: OpenAppStart,
    ) : OpenAppStep

    /** No instance, and no deployment to create one from. */
    data object NoDeployment : OpenAppStep
}

/** One workspace a switcher lists: an instance of the package, with its name and organization ([CalimeroClient.workspaces]). */
data class Workspace(
    val appId: String,
    val name: String,
    /** The organization's id. */
    val org: String,
    /** The organization's name, when [CalimeroClient.workspaces] could read it. */
    val orgName: String?,
    /** The deployment the instance was created from, null for none. */
    val deployment: String?,
    /** The instance as `GET /apps` lists it. */
    val app: AppInfo,
)

/** Where [CalimeroClient.openApp] keeps the workspace a person opened, per package. */
interface WorkspaceStore {
    /** The workspace (an app id) kept for [packageName], or null. */
    fun load(packageName: String): String?

    /** Keep [appId] as [packageName]'s workspace. */
    fun save(
        packageName: String,
        appId: String,
    )

    /** Forget [packageName]'s workspace. */
    fun clear(packageName: String)
}

/** What a [WorkspaceStore]'s keys start with ([workspaceStorageKey]). */
const val WORKSPACE_STORAGE_KEY_PREFIX: String = "calimero.workspace."

/** The key a [WorkspaceStore] keeps [packageName]'s workspace under: `calimero.workspace.<package>`. */
fun workspaceStorageKey(packageName: String): String = WORKSPACE_STORAGE_KEY_PREFIX + packageName

/** A [WorkspaceStore] in memory, starting with [initial] (package -> app id): tests, and apps that pick on every launch. */
class MemoryWorkspaceStore(
    initial: Map<String, String> = emptyMap(),
) : WorkspaceStore {
    private val values = HashMap(initial.mapKeys { workspaceStorageKey(it.key) })

    @Synchronized override fun load(packageName: String): String? = values[workspaceStorageKey(packageName)]

    @Synchronized override fun save(
        packageName: String,
        appId: String,
    ) {
        values[workspaceStorageKey(packageName)] = appId
    }

    @Synchronized override fun clear(packageName: String) {
        values.remove(workspaceStorageKey(packageName))
    }
}

/**
 * A [WorkspaceStore] in a [SessionStore]'s values ([workspaceStorageKey]), beside the session:
 * `EncryptedSessionStore` keeps it across launches, as mero-compose's `MeroAppSession` keeps the
 * consent request there.
 */
class SessionStoreWorkspaceStore(
    private val store: SessionStore,
) : WorkspaceStore {
    override fun load(packageName: String): String? = store.value(workspaceStorageKey(packageName))

    override fun save(
        packageName: String,
        appId: String,
    ) = store.setValue(workspaceStorageKey(packageName), appId)

    override fun clear(packageName: String) = store.setValue(workspaceStorageKey(packageName), null)
}

/** The path segment that keeps a workspace: `…/w/{appId}`. */
private val WORKSPACE_SEGMENT = Regex("/w/([^/?#]+)")

/**
 * The workspace (an instance's app id) [path] keeps, from its `/w/{appId}` segment (percent-decoded),
 * or null; a deep link's path, say. (== mero-js `workspaceFromPath`.)
 */
fun workspaceFromPath(path: String): String? {
    val match = WORKSPACE_SEGMENT.find(path) ?: return null
    return decodeUriComponent(match.groupValues[1])
}

/**
 * [path] keeping workspace [appId]: its `/w/{…}` segment replaced, or `w/{appId}` added after it
 * (`/1.0.0/` → `/1.0.0/w/{appId}`), the id percent-encoded. (== mero-js `withWorkspace`.)
 */
fun withWorkspace(
    path: String,
    appId: String,
): String {
    val segment = "/w/${encodeUriComponent(appId)}"
    if (WORKSPACE_SEGMENT.containsMatchIn(path)) return WORKSPACE_SEGMENT.replaceFirst(path, Regex.escapeReplacement(segment))
    return path.trimEnd('/') + segment
}

/** The characters JavaScript's `encodeURIComponent` leaves as they are. */
private const val URI_UNRESERVED = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.!~*'()"

/** JavaScript's `encodeURIComponent`: UTF-8, every byte outside [URI_UNRESERVED] as `%XX`. */
private fun encodeUriComponent(value: String): String {
    val out = StringBuilder()
    for (byte in value.encodeToByteArray()) {
        val c = (byte.toInt() and 0xff)
        if (c < 0x80 && URI_UNRESERVED.indexOf(c.toChar()) >= 0) out.append(c.toChar()) else out.append('%').append("%02X".format(c))
    }
    return out.toString()
}

/** JavaScript's `decodeURIComponent` (`+` stays `+`), or null where it would throw. */
@Suppress("ReturnCount")
private fun decodeUriComponent(value: String): String? {
    val bytes = ByteArrayOutputStream()
    var i = 0
    while (i < value.length) {
        val c = value[i]
        if (c == '%') {
            if (i + 2 >= value.length) return null
            val byte = value.substring(i + 1, i + 3).toIntOrNull(16) ?: return null
            bytes.write(byte)
            i += 3
        } else {
            bytes.write(c.toString().encodeToByteArray())
            i += 1
        }
    }
    val raw = bytes.toByteArray()
    val decoder =
        Charsets.UTF_8
            .newDecoder()
            .onMalformedInput(java.nio.charset.CodingErrorAction.REPORT)
            .onUnmappableCharacter(java.nio.charset.CodingErrorAction.REPORT)
    return runCatching { decoder.decode(java.nio.ByteBuffer.wrap(raw)).toString() }.getOrNull()
}

/** The flow of [CalimeroClient.openApp] (== mero-js `openApp` in `client/open-app.ts`). */
internal class OpenAppFlow(
    private val client: CalimeroClient,
    private val options: OpenAppOptions,
) {
    private val pkg = options.packageName
    private val deployment = options.deployment?.takeIf { it.isNotEmpty() }
    private var signedUp = false

    init {
        require(pkg.isNotEmpty()) { "openApp needs the package" }
    }

    suspend fun run(): OpenAppStep {
        if (client.session != null) return afterSignIn()
        if (options.start == OpenAppStart.SignUp) return signUp()
        try {
            client.signIn(options.passkey, SignInOptions(options.origin))
        } catch (_: PasskeyUnknownHere) {
            return signUp()
        } catch (_: PasskeyCancelled) {
            return OpenAppStep.Cancelled(OpenAppStart.SignIn)
        }
        // `PasskeySiteRefused` and every other refusal reach the caller as they are: never retried.
        return afterSignIn()
    }

    private fun opened(
        appId: String,
        apps: List<AppInfo>,
    ): OpenAppStep.Open {
        options.workspaceStore?.save(pkg, appId)
        return OpenAppStep.Open(appId, apps.firstOrNull { it.appId == appId }, signedUp)
    }

    private suspend fun afterSignIn(): OpenAppStep {
        val apps = client.appsOf(pkg)
        val wanted = options.workspace ?: options.workspaceStore?.load(pkg)
        if (wanted != null && apps.any { it.appId == wanted }) return opened(wanted, apps)
        if (apps.size == 1) return opened(apps[0].appId, apps)
        if (apps.size > 1) {
            return OpenAppStep.Pick(apps) { appId ->
                require(apps.any { it.appId == appId }) { "$appId is not one of the instances offered" }
                opened(appId, apps)
            }
        }
        return create()
    }

    /** No instance yet: the session, bound to this package's frontend, creates one itself. */
    private suspend fun create(): OpenAppStep {
        val deployment = deployment ?: return OpenAppStep.NoDeployment
        val name = options.install.name ?: pkg
        val newOrg =
            when (val org = options.install.newOrg) {
                OpenAppNewOrg.SameAsInstance -> name
                is OpenAppNewOrg.Named -> org.name
                OpenAppNewOrg.None -> null
            }
        val base =
            buildMap<String, JsonElement> {
                put("package", JsonPrimitive(pkg))
                put("deployment", JsonPrimitive(deployment))
                put("name", JsonPrimitive(name))
                options.install.initArgs?.let { put("initArgs", it) }
            }

        fun withNewOrg(org: String) = JsonObject(base + ("newOrg" to buildJsonObject { put("name", org) }))
        val org = options.install.org?.takeIf { it.isNotEmpty() }
        val first =
            when {
                org != null -> JsonObject(base + ("org" to JsonPrimitive(org)))
                newOrg != null -> withNewOrg(newOrg)
                else -> JsonObject(base)
            }
        return try {
            try {
                send(first)
            } catch (e: CalimeroError) {
                if (e.status != HTTP_BAD_REQUEST) throw e
                when {
                    // A standalone release makes an organization of its own: name none.
                    e.code == "STANDALONE_INSTANCE" && "org" in first -> send(newOrg?.let(::withNewOrg) ?: JsonObject(base))
                    // In several organizations and none named: a new one for the instance.
                    e.code == "ORG_REQUIRED" && "org" !in first && "newOrg" !in first -> send(withNewOrg(name))
                    // A release whose instances go into an organization the person is in: their only one.
                    e.code == "ORG_INSTANCE" && "newOrg" in first -> send(JsonObject(base))
                    else -> throw e
                }
            }
        } catch (e: InstancesFull) {
            OpenAppStep.Full(e)
        }
    }

    /** `POST /apps` with [body], then open the instance it created. */
    private suspend fun send(body: JsonObject): OpenAppStep {
        val made = client.createApp(body) as? JsonObject
        val appId = made.string("appId") ?: error("POST /apps answers appId")
        return opened(appId, client.appsOf(pkg))
    }

    private suspend fun signUp(): OpenAppStep {
        val signUpOptions =
            SignUpOptions(
                origin = options.origin,
                invite = options.invite?.takeIf { it.isNotEmpty() },
                deployment = deployment,
                admission = options.admission?.takeIf { it.isNotEmpty() },
            )
        val begin = client.signUpBegin(options.name, signUpOptions)
        val challengeId = begin.string("challengeId").orEmpty()
        val registration =
            try {
                options.passkey.create(begin["options"] as? JsonObject ?: JsonObject(emptyMap()))
            } catch (_: PasskeyCancelled) {
                return OpenAppStep.Cancelled(OpenAppStart.SignUp)
            }

        suspend fun finish(admission: String?): OpenAppStep {
            try {
                val next = admission?.takeIf { it.isNotEmpty() } ?: signUpOptions.admission
                client.signUpFinish(options.passkey, challengeId, registration, signUpOptions.copy(admission = next))
            } catch (e: AdmissionRequired) {
                return OpenAppStep.NeedsAdmission(e, registration) { next -> finish(next) }
            }
            signedUp = true
            return afterSignIn()
        }
        return finish(signUpOptions.admission)
    }
}

/** `400`: a refusal `POST /apps` answers with a code [OpenAppFlow] acts on. */
private const val HTTP_BAD_REQUEST = 400
