package com.calimero.mero.app

import com.calimero.mero.invite.InviteCodec
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

/** An invitation reads the payload keys of 0.x links as well as the current ones, and writes the current ones. */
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
    fun `it encodes the current keys only`() {
        val json = Json.parseToJsonElement(OrgInvitation("org1", "inv_abc", "app1", "Acme").toJson().toString()).jsonObject
        assertEquals("org1", json["orgId"]?.jsonPrimitive?.content)
        assertEquals("app1", json["instanceId"]?.jsonPrimitive?.content)
        assertFalse(json.containsKey("namespaceId"))
        assertFalse(json.containsKey("contextId"))
    }

    @Test
    fun `a payload with no organization does not decode`() {
        assertNull(OrgInvitation.decodeJson("""{"invitation":"inv_abc"}"""))
    }
}
