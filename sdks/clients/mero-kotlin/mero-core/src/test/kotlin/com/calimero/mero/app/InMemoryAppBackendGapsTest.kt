package com.calimero.mero.app

import com.calimero.mero.testkit.InMemoryAppBackend
import com.calimero.mero.testkit.RecordingInstanceContract
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/** Names, leaving and members on the in-memory backend. (Swift `InMemoryAppBackendGapsTests`.) */
class InMemoryAppBackendGapsTest {
    private class Seeded(
        val backend: InMemoryAppBackend,
        val organization: String,
        val group: String,
        val instance: String,
    )

    private suspend fun seeded(): Seeded {
        val backend = InMemoryAppBackend()
        val organization = backend.foundOrganization("Team").orgId
        val group = backend.createTeam(organization, "boards", isPublic = true)
        val instance = backend.createInstance(group, backend.applicationId, "Roadmap", JsonObject(emptyMap()))
        return Seeded(backend, organization, group, instance)
    }

    private inline fun <reified T : Throwable> assertThrows(block: () -> Unit) {
        try {
            block()
            fail("expected ${T::class.simpleName}")
        } catch (e: Throwable) {
            if (e !is T) throw e
        }
    }

    @Test
    fun `instances and groups carry their names`() =
        runBlocking {
            val s = seeded()
            val backend = s.backend
            assertEquals(listOf(AppInstanceEntry(s.instance, "Roadmap")), backend.listInstanceEntries(s.group))
            assertEquals(AppMetadata("Roadmap"), backend.instanceMetadata(s.group, s.instance))
            assertEquals("boards", backend.groupMetadata(s.group)?.name)
            assertNull(backend.groupMetadata("nope"))

            backend.setInstanceName(s.group, s.instance, "Q3")
            backend.setGroupName(s.group, "planning")
            backend.setGroupName(s.organization, "Crew")
            assertEquals("Q3", backend.listInstanceEntries(s.group).first().name)
            assertEquals("planning", backend.listTeams(s.organization).first().name)
            assertEquals("Crew", backend.listOrganizations().first().name)
            assertThrows<IllegalArgumentException> { runBlocking { backend.setGroupName("nope", "x") } }
        }

    @Test
    fun `members, roles and names`() =
        runBlocking {
            val s = seeded()
            val backend = s.backend
            val bob = "b0".repeat(32)
            val founder = backend.listMembers(s.organization)
            assertEquals(listOf(AppMember(backend.account, "Admin")), founder)
            assertTrue(founder[0].isAdmin)

            backend.groupMembers = backend.groupMembers + (s.organization to founder + AppMember(bob, "Member", "Bob"))
            backend.setMemberName(s.organization, "Ana")
            backend.setMemberRole(s.organization, bob, GovernanceMemberRole.ReadOnly)
            assertEquals(
                listOf(AppMember(backend.account, "Admin", "Ana"), AppMember(bob, "ReadOnly", "Bob")),
                backend.listMembers(s.organization),
            )

            backend.removeMember(s.organization, bob)
            assertEquals(listOf(backend.account), backend.listMembers(s.organization).map { it.identity })
            assertThrows<IllegalArgumentException> {
                runBlocking { backend.setMemberRole(s.organization, bob, GovernanceMemberRole.Admin) }
            }
        }

    @Test
    fun `joining makes the account a member`() =
        runBlocking {
            val backend = InMemoryAppBackend()
            val organization = "7d".repeat(32)
            backend.joinOrganization(organization, InMemoryAppBackend.invitation(organization))
            assertEquals(listOf(AppMember(backend.account, "Member")), backend.listMembers(organization))
        }

    @Test
    fun `leaving and deleting`() =
        runBlocking {
            val s = seeded()
            val backend = s.backend
            backend.leaveTeam(s.group)
            assertFalse("leaving a team leaves its instances", backend.isMember(s.instance))
            assertEquals("an open team stays listed", listOf(s.group), backend.listTeams(s.organization).map { it.groupId })

            backend.joinInstance(s.instance)
            backend.removeInstance(s.group, s.instance)
            assertEquals(emptyList<String>(), backend.listInstances(s.group))
            assertFalse(backend.isMember(s.instance))

            backend.deleteTeam(s.group)
            assertEquals(emptyList<Team>(), backend.listTeams(s.organization))

            backend.leaveOrganization(s.organization)
            assertEquals(emptyList<Organization>(), backend.listOrganizations())
            assertEquals(emptyList<AppMember>(), backend.groupMembers[s.organization])
            assertTrue(backend.log.contains("leaveOrganization ${s.organization}"))
        }

    @Test
    fun `a backend of an app's own refuses the new calls by name`() =
        runBlocking {
            try {
                MinimalBackend().listMembers("g")
                fail("expected a refusal")
            } catch (e: UnsupportedOperationException) {
                assertTrue(e.message!!.startsWith("listMembers"))
            }
        }

    @Test
    fun `a bound contract is what a generated client calls`() {
        val calling: InstanceContractCalling = RecordingInstanceContract().bound("ctx")
        assertEquals("ctx", (calling as BoundInstanceContract).instanceId)
    }
}

/** A backend written before the names and members calls: the defaults keep it compiling. */
private class MinimalBackend : MeroInstanceBackend {
    override val account = ""
    override val contract: InstanceContract = SignedOutInstanceContract
    override val hasRelay = false
    override val canSubscribe = false

    override suspend fun listOrganizations(): List<Organization> = emptyList()

    override suspend fun listTeams(orgId: String): List<Team> = emptyList()

    override suspend fun listInstances(groupId: String): List<String> = emptyList()

    override suspend fun isMember(instanceId: String): Boolean = false

    override suspend fun joinInstance(instanceId: String) = Unit

    override suspend fun foundOrganization(name: String): AppFoundedOrganization = AppFoundedOrganization("", false)

    override suspend fun createTeam(
        orgId: String,
        name: String,
        isPublic: Boolean,
    ): String = ""

    override suspend fun createInstance(
        groupId: String,
        applicationId: String,
        name: String,
        initArgs: JsonElement,
    ): String = ""

    override suspend fun createInvitation(orgId: String): OrgInvitation = InMemoryAppBackend.invitation(orgId)

    override suspend fun joinOrganization(
        orgId: String,
        invitation: OrgInvitation,
    ): AppJoinedOrganization = AppJoinedOrganization(orgId, false, "")

    override fun events(instanceId: String): Flow<AppInstanceEvent> = emptyFlow()
}
