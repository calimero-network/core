package com.calimero.mero.agentgate

import com.calimero.mero.crypto.Hex
import com.calimero.mero.tee.DcapVerifiedReport
import com.calimero.mero.tee.DcapVerify
import com.calimero.mero.tee.FirmwarePair
import com.calimero.mero.tee.TeeFixtures
import com.calimero.mero.tee.TeeFixtures.AT
import com.calimero.mero.tee.TeeFixtures.COLLATERAL
import com.calimero.mero.tee.TeeFixtures.CURRENT
import com.calimero.mero.tee.TeeFixtures.GENUINE
import com.calimero.mero.tee.TeeFixtures.QUOTE_B64
import com.calimero.mero.tee.TeeFixtures.SAMPLE
import com.calimero.mero.tee.TeeFixtures.SAMPLE_TD
import com.calimero.mero.tee.TransportQuote
import com.calimero.mero.tee.assertRefuses
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Port of mero-js `src/agent-gate/policy.test.ts`, on the same real quote and signed KMS files. */
class AgentPolicyTest {
    /** The sample quote's image as an agent allowlist, written the way a release may write it. */
    private fun policy() =
        AgentPolicy(
            schemaVersion = 1,
            role = "agent",
            profile = "locked-read-only",
            allowedTcbStatuses = listOf(SAMPLE.status.lowercase()),
            allowedMrtd = listOf("0x${Hex.encode(SAMPLE_TD.mrTd).uppercase()}"),
            allowedRtmr0 = listOf(Hex.encode(SAMPLE_TD.rtMr0)),
            allowedRtmr1 = listOf(Hex.encode(SAMPLE_TD.rtMr1)),
            allowedRtmr2 = listOf(Hex.encode(SAMPLE_TD.rtMr2)),
            allowedRtmr3 = listOf(Hex.encode(SAMPLE_TD.rtMr3)),
        )

    private val args =
        TransportQuote(QUOTE_B64, Hex.encode(SAMPLE_TD.reportData.copyOfRange(0, 32)), Hex.encode(SAMPLE_TD.reportData.copyOfRange(32, 64)))

    private fun verifier(p: AgentPolicy) = agentQuoteVerifier(p, fetchCollateral = { CURRENT }, dcapVerify = GENUINE, now = { AT })

    // The gate's quote is held to the same TCB evaluation data floor as a node's.
    @Test
    fun `refuses a quote whose collateral is below the TCB evaluation data floor`() {
        val old = agentQuoteVerifier(policy(), fetchCollateral = { COLLATERAL }, now = { AT })
        assertRefuses("Intel TCB evaluation data 17, older than the minimum 20") { runBlocking { old.verify(args) } }
    }

    @Test
    fun `accepts a genuine quote of an image the policy lists, fetching its collateral`() {
        assertTrue(runBlocking { verifier(policy()).verify(args) })
    }

    @Test
    fun `refuses a register outside the policy`() {
        assertRefuses("RTMR3") { runBlocking { verifier(policy().copy(allowedRtmr3 = listOf("a".repeat(96)))).verify(args) } }
    }

    @Test
    fun `refuses a quote whose TCB status the policy does not list`() {
        val outOfDate =
            DcapVerify { quote, collateral, nowSecs ->
                val genuine = GENUINE.verify(quote, collateral, nowSecs)
                DcapVerifiedReport("OutOfDate", genuine.advisoryIds, genuine.report)
            }
        val strict = agentQuoteVerifier(policy(), fetchCollateral = { CURRENT }, dcapVerify = outOfDate, now = { AT })
        assertRefuses("TCB status") { runBlocking { strict.verify(args) } }
    }

    @Test
    fun `accepts uptodate with or without outofdate, and refuses another status`() {
        verifier(policy().copy(allowedTcbStatuses = listOf("uptodate", "outofdate")))
        for (list in listOf(listOf("uptodate", "outofdate", "revoked"), listOf("uptodate", "swhardeningneeded"), listOf("outofdate"))) {
            assertRefuses("only [\"uptodate\"]") { verifier(policy().copy(allowedTcbStatuses = list)) }
        }
    }

    @Test
    fun `refuses a policy whose list holds something other than strings`() {
        val json = """{"allowed_tcb_statuses":["uptodate",7],"allowed_mrtd":["aa"]}"""
        assertRefuses("allowed_tcb_statuses") { AgentPolicy.fromJson(Json.parseToJsonElement(json) as JsonObject) }
    }

    @Test
    fun `accepts nothing from an empty list, as the gate's own verifier`() {
        assertRefuses("allowed_rtmr0 is empty") { verifier(policy().copy(allowedRtmr0 = emptyList())) }
    }

    @Test
    fun `refuses a status no DCAP verifier reports`() {
        assertRefuses("only [\"uptodate\"]") { verifier(policy().copy(allowedTcbStatuses = listOf("uptodate", "Fine"))) }
    }

    // ---- firmware pairs ----

    private val real = FirmwarePair(Hex.encode(SAMPLE_TD.mrTd).uppercase(), Hex.encode(SAMPLE_TD.rtMr0))
    private val other = FirmwarePair("c".repeat(96), "d".repeat(96))

    // Legacy lists that match nothing, so only the pairs can admit the quote.
    private fun paired(vararg pairs: FirmwarePair) =
        policy().copy(allowedMrtd = listOf("e".repeat(96)), allowedRtmr0 = emptyList(), allowedFirmware = pairs.toList())

    @Test
    fun `admits either listed firmware pair`() {
        assertTrue(runBlocking { verifier(paired(other, real)).verify(args) })
        assertTrue(runBlocking { verifier(paired(real, other)).verify(args) })
    }

    @Test
    fun `refuses a mixed firmware pair`() {
        val mixed = listOf(FirmwarePair(real.mrtd, other.rtmr0), FirmwarePair(other.mrtd, real.rtmr0))
        assertRefuses("not an image") { runBlocking { verifier(policy().copy(allowedFirmware = mixed)).verify(args) } }
    }

    @Test
    fun `refuses an empty or malformed pair list, never falling back`() {
        for (list in listOf(emptyList(), listOf(FirmwarePair(real.mrtd, "ab")))) {
            assertRefuses("allowed_firmware") { verifier(policy().copy(allowedFirmware = list)) }
        }
        val pair = """{"mrtd":"${real.mrtd}","rtmr0":"${real.rtmr0}"}"""
        for (firmware in listOf("null", "\"nope\"", """[["${real.mrtd}","${real.rtmr0}"]]""", """[{"mrtd":"${real.mrtd}"}]""")) {
            val json = """{"allowed_firmware":$firmware}"""
            assertRefuses("allowed_firmware") { AgentPolicy.fromJson(Json.parseToJsonElement(json) as JsonObject) }
        }
        val read = AgentPolicy.fromJson(Json.parseToJsonElement("""{"allowed_firmware":[$pair]}""") as JsonObject)
        assertEquals(listOf(real), read.allowedFirmware)
    }

    private val kmsBody = TeeFixtures.text("sealed/mero-kms-v2.3.87.kms-attestation-policy.json")
    private val kmsBundle = TeeFixtures.text("sealed/mero-kms-v2.3.87.kms-attestation-policy.json.bundle.json")

    @Test
    fun `is a file the KMS release workflow signed, and an agent allowlist`() {
        // Genuinely signed by the KMS workflow, but the KMS's own policy, not an agent one.
        assertRefuses("not an agent one") { verifySignedAgentPolicy(kmsBody, kmsBundle) }
    }

    @Test
    fun `refuses a file signed by any other workflow`() {
        val node = TeeFixtures.text("sealed/mero-tee-v2.3.87.published-mrtds.json")
        val nodeBundle = TeeFixtures.text("sealed/mero-tee-v2.3.87.published-mrtds.json.bundle.json")
        assertRefuses("release-kms.yaml") { verifySignedAgentPolicy(node, nodeBundle) }
    }

    @Test
    fun `refuses a file whose bytes are not the signed ones`() {
        assertRefuses("SHA-256") { verifySignedAgentPolicy("$kmsBody ", kmsBundle) }
    }
}
