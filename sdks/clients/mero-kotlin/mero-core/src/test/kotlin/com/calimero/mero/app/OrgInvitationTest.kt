package com.calimero.mero.app

import com.calimero.mero.invite.InviteCodec
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

/** An invitation reads and writes only the current payload keys. */
class OrgInvitationTest {
    @Test
    fun `a payload with only the 0x keys does not decode`() {
        val legacy = """{"invitation":"inv_abc","namespaceId":"org1","contextId":"app1","name":"Acme"}"""
        assertNull(OrgInvitation.decodeJson(legacy))
        assertNull(OrgInvitation.decode(InviteCodec.encode(legacy)))
    }

    @Test
    fun `the current keys decode`() {
        val current = """{"invitation":"inv_abc","orgId":"org1","instanceId":"app1","name":"Acme"}"""
        assertEquals(OrgInvitation("org1", "inv_abc", "app1", "Acme"), OrgInvitation.decodeJson(current))
    }

    @Test
    fun `it writes only the current keys`() {
        val json = Json.parseToJsonElement(OrgInvitation("org1", "inv_abc", "app1", "Acme").toJson().toString()).jsonObject
        assertEquals("org1", json["orgId"]?.jsonPrimitive?.content)
        assertEquals("app1", json["instanceId"]?.jsonPrimitive?.content)
        assertNull(json["namespaceId"])
        assertNull(json["contextId"])
    }

    @Test
    fun `a payload with no organization does not decode`() {
        assertNull(OrgInvitation.decodeJson("""{"invitation":"inv_abc"}"""))
    }
}
