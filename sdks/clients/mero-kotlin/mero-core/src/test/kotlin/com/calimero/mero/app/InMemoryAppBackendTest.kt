package com.calimero.mero.app

import com.calimero.mero.testkit.InMemoryAppBackend
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.yield
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.IOException

/**
 * mero-testkit's [InMemoryAppBackend], which apps test their view models against, behaves like a
 * relay as far as a view model can tell. (Swift `InMemoryAppBackendTests`.)
 */
class InMemoryAppBackendTest {
    @Test
    fun `founding then creating fills the listings`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            val founded = backend.foundOrganization("Team")
            val group = backend.createTeam(founded.orgId, "general", isPublic = true)
            val init = buildJsonObject { put("name", "general") }
            val instance = backend.createInstance(group, backend.applicationId, "general", init)

            val organizations = backend.listOrganizations()
            assertEquals(listOf(founded.orgId), organizations.map { it.id })
            assertEquals("Team", organizations.first().name)
            assertEquals(64, founded.orgId.length)
            assertTrue(founded.haEnabled)
            assertEquals(listOf(Team(group, "general", listOf(instance), isPublic = true)), backend.listTeams(founded.orgId))
            assertEquals(listOf(instance), backend.listInstances(group))
            assertTrue("the creator is a member of what it creates", backend.isMember(instance))
            assertEquals(setOf(group), backend.publicTeams)
            assertEquals(init, backend.initArgs[instance])
            assertEquals(
                listOf(
                    "foundOrganization Team",
                    "createTeam ${founded.orgId} general open",
                    "createInstance $group ${backend.applicationId} general",
                    "listOrganizations",
                    "listTeams ${founded.orgId}",
                    "listInstances $group",
                    "isMember $instance",
                ),
                backend.log,
            )
        }

    @Test
    fun `joining gives a relayless account its relay`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            backend.hasRelay = false
            val organization = "7d".repeat(32)
            try {
                backend.contract.query("c", "get", JsonObject(emptyMap()))
                fail("a relayless contract refuses")
            } catch (_: SignedOutException) {
            }

            val invitation = InMemoryAppBackend.invitation(organization)
            val joined = backend.joinOrganization(organization, invitation)

            assertTrue(joined.published)
            assertEquals("https://relay.test", joined.relayUrl)
            assertTrue(backend.hasRelay)
            assertEquals(listOf(organization), backend.listOrganizations().map { it.id })
            assertEquals(organization, invitation.orgId)
            assertEquals(invitation, OrgInvitation.decode(invitation.encoded()))
        }

    @Test
    fun `joining an instance makes the account a member`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            assertFalse(backend.isMember("ctx"))
            backend.joinInstance("ctx")
            assertTrue(backend.isMember("ctx"))
        }

    @Test
    fun `failure fails every admin call`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            backend.failure = IOException("offline")
            try {
                backend.listOrganizations()
                fail("expected the failure")
            } catch (e: IOException) {
                assertEquals("offline", e.message)
            }
            assertEquals(listOf("listOrganizations"), backend.log)
        }

    @Test
    fun `emitted events reach their instance's stream only`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            val seen = async { backend.events("a").toList() }
            withTimeout(5_000) { while (backend.subscriberCount == 0) yield() }
            backend.emit(AppInstanceEvent("b", "StateMutation"))
            backend.emit(AppInstanceEvent("a", "StateMutation"))
            backend.finishEvents()
            assertEquals(listOf(AppInstanceEvent("a", "StateMutation")), seen.await())
        }

    @Test
    fun `no stream without a subscription`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            backend.canSubscribe = false
            assertEquals(emptyList<AppInstanceEvent>(), backend.events("a").toList())
        }
}
