package com.calimero.mero.tee

import com.calimero.mero.CalimeroClient
import com.calimero.mero.CalimeroClientOptions
import com.calimero.mero.CalimeroSession
import com.calimero.mero.CloudPolicy
import com.calimero.mero.CloudRetryOptions
import com.calimero.mero.MOCK_QUOTE_HEADER
import com.calimero.mero.crypto.Hex
import com.calimero.mero.crypto.base64
import com.calimero.mero.crypto.concat
import kotlinx.serialization.json.JsonObject
import okhttp3.Request
import okhttp3.Response

/** A cluster of stand-in nodes on one fake network; each attests with a mock quote. */
internal class Cluster(
    vararg answers: (JsonObject, String) -> Answer,
    /** Hosts other than the nodes (a node directory, say). */
    val extra: (Request) -> Response? = { null },
) {
    val nodes = answers.mapIndexed { i, answer -> StandInNode("https://node$i.example", answer) }
    val net =
        FakeNet { request, body ->
            nodes.firstOrNull { request.url.toString().startsWith(it.base) }?.let { node ->
                if (request.url.encodedPath == "/attestation") attest(node, request) else node.handle(request, body)
            } ?: extra(request)
        }

    private fun attest(
        node: StandInNode,
        request: Request,
    ): Response {
        val nonce = Hex.decode(request.url.queryParameter("nonce")!!, "nonce", 32)
        val binding = transportKeyBinding(ByteArray(32), node.transportKey)
        val quote = concat(MOCK_QUOTE_HEADER.encodeToByteArray(), nonce, binding)
        return FakeNet.respond(
            request,
            200,
            """{"quote":"${base64(quote)}","transportKey":"${Hex.encode(node.transportKey)}","mock":true,"release":{"version":"0.0.0","profile":"dev"}}""",
        )
    }

    fun client(
        allowMock: Boolean = true,
        onSession: ((CalimeroSession?) -> Unit)? = null,
    ) = CalimeroClient(
        CalimeroClientOptions(
            baseUrl = nodes[0].base,
            nodes = nodes.drop(1).map { it.base },
            policy = CloudPolicy(allowMock = allowMock),
            httpClient = net.client,
            retry = CloudRetryOptions(baseDelayMs = 1),
            onSession = onSession,
        ),
    )
}
