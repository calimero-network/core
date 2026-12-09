package com.calimero.mero

import com.calimero.mero.http.trimBase
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/**
 * The header a relayed answer names the nodes holding what it was about in (comma-separated base
 * URLs), core's `calimero_client::HOLDERS_HEADER`.
 */
internal const val HOLDERS_HEADER = "x-calimero-holders"

/** Most organizations and apps whose holder is kept; past it, they are all forgotten (core's `MAX_HOLDER_HINTS`). */
internal const val MAX_HOLDER_HINTS = 1024

/**
 * The holders a relay named, as core's Rust client keeps them: a request about an organization or
 * app goes to the node that holds it, not through a node that relays it, since the relay only adds
 * a hop
 * ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
 */
internal class Holders {
    private val known = HashMap<String, String>()

    /** The holder known for [subject]. */
    @Synchronized
    fun get(subject: String): String? = known[subject]

    /**
     * Learn the first holder [header] (the answer's [HOLDERS_HEADER]) names for [subject]; one that
     * is [inUse] (the node the request went to) forgets it, and an answer that names none leaves
     * what is known.
     */
    @Synchronized
    fun learn(
        subject: String,
        header: String?,
        inUse: String,
    ) {
        val url = named(header) ?: return
        if (url == inUse.trimBase()) {
            known.remove(subject)
            return
        }
        if (known.size >= MAX_HOLDER_HINTS && subject !in known) known.clear()
        known[subject] = url
    }

    /** Send requests about [subject] to the node in use again, until a relay names its holders anew. */
    @Synchronized
    fun forget(subject: String) {
        known.remove(subject)
    }

    companion object {
        /**
         * What a request is about, as its holder is kept: `org:{org}` for a route under `orgs/{org}`
         * or a `POST apps` whose [body] names `org`, `app:{app}` for one under `apps/{app}`. Null for
         * any other. [path] is relative to the node, query included.
         */
        fun subject(
            method: String,
            path: String,
            body: JsonObject?,
        ): String? {
            val parts = path.trimStart('/').substringBefore('?').split('/')
            val kind = parts[0]
            val id = parts.getOrNull(1)
            val org = (body?.get("org") as? JsonPrimitive)?.takeIf { it.isString }?.content
            return when {
                kind == "orgs" && !id.isNullOrEmpty() -> "org:$id"
                kind == "apps" && !id.isNullOrEmpty() -> "app:$id"
                kind == "apps" && id == null && method == "POST" && !org.isNullOrEmpty() -> "org:$org"
                else -> null
            }
        }

        /**
         * Whether a request may be sent to another node after one failed to answer it: a read, or a
         * call that carries its idempotency key and no passkey's approval (`confirm`, whose challenge
         * is single-use).
         */
        fun safeToResend(
            method: String,
            body: JsonObject?,
        ): Boolean {
            if (method == "GET" || method == "HEAD") return true
            if (body == null || body.containsKey("confirm")) return false
            return (body["idempotencyKey"] as? JsonPrimitive)?.isString == true
        }

        /** The first holder [header] names, without a trailing `/`. */
        fun named(header: String?): String? =
            header
                ?.split(',')
                ?.map { it.trim().trimBase() }
                ?.firstOrNull { it.startsWith("https://") || it.startsWith("http://") }

        /** [bytes] as a JSON object, or null. */
        fun jsonObject(bytes: ByteArray?): JsonObject? =
            bytes?.let { runCatching { Json.parseToJsonElement(it.decodeToString()) as? JsonObject }.getOrNull() }
    }
}
