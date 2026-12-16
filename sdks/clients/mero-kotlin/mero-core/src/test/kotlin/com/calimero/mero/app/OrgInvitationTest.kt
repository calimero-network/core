package com.calimero.mero.app

import com.calimero.mero.invite.InviteCodec
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** An invitation reads and writes both the current payload keys and the 0.x ones, for the deprecation window. */
class OrgInvitationTest {
    private val legacy = """{"invitation":"inv_abc","namespaceId":"org1","contextId":"app1","name":"Acme"}"""

    @Test
    fun `a 0x payload decodes`() {
        assertEquals(OrgInvitation("org1", "inv_abc", "app1", "Acme"), OrgInvitation.decodeJson(legacy))
        assertEquals(OrgInvitation("org1", "inv_abc", "app1", "Acme"), OrgInvitation.decode(InviteCodec.encode(legacy)))
    }

    @Test
    fun `a 0x payload without an instance decodes`() {
        assertEquals(
            OrgInvitation("org1", "inv_abc"),
            OrgInvitation.decodeJson("""{"invitation":"inv_abc","namespaceId":"org1"}"""),
        )
    }

    @Test
    fun `the current keys decode and win over the old ones`() {
        val both = """{"invitation":"inv_abc","orgId":"new","instanceId":"i","namespaceId":"old","contextId":"c"}"""
        assertEquals(OrgInvitation("new", "inv_abc", "i"), OrgInvitation.decodeJson(both))
    }

    @Test
    fun `it writes both key sets, so a 0x reader reads it`() {
        val json = Json.parseToJsonElement(OrgInvitation("org1", "inv_abc", "app1", "Acme").toJson().toString()).jsonObject
        assertEquals("org1", json["orgId"]?.jsonPrimitive?.content)
        assertEquals("app1", json["instanceId"]?.jsonPrimitive?.content)
        assertEquals("org1", json["namespaceId"]?.jsonPrimitive?.content)
        assertEquals("app1", json["contextId"]?.jsonPrimitive?.content)
    }

    @Test
    fun `a link written now decodes with only the 0x keys`() {
        val written = OrgInvitation("org1", "inv_abc", "app1", "Acme").encoded()
        val payload = Json.parseToJsonElement(requireNotNull(InviteCodec.decode(written))).jsonObject
        val asOldBuildReads =
            """{"invitation":"${payload["invitation"]?.jsonPrimitive?.content}","namespaceId":"${payload["namespaceId"]?.jsonPrimitive?.content}",""" +
                """"contextId":"${payload["contextId"]?.jsonPrimitive?.content}"}"""
        assertEquals(OrgInvitation("org1", "inv_abc", "app1"), OrgInvitation.decodeJson(asOldBuildReads))
    }

    @Test
    fun `a payload with no organization does not decode`() {
        assertNull(OrgInvitation.decodeJson("""{"invitation":"inv_abc"}"""))
    }
}
