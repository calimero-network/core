@file:Suppress("DEPRECATION")

package com.calimero.mero.app

import com.calimero.mero.OrgCapabilities
import com.calimero.mero.testkit.InMemoryAppBackend
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The names before the glossary's keep working, as deprecated aliases of the current ones. (Swift `DeprecatedNamesTests`.) */
class DeprecatedNamesTest {
    @Test
    fun `the old backend methods and types reach the current ones`() =
        runBlocking {
            val backend: MeroAppBackend = InMemoryAppBackend()
            val founded: AppFoundedNamespace = backend.foundNamespace("Crew")
            val team = backend.createSubgroup(founded.namespaceId, "general", isPublic = true)
            val instance = backend.createContext(team, "com.example.app", "board", JsonObject(emptyMap()))

            val namespaces: List<AppNamespace> = backend.listNamespaces()
            assertEquals(listOf(founded.orgId), namespaces.map { it.id })
            val subgroups: List<AppSubgroup> = backend.listSubgroups(founded.orgId)
            assertEquals(listOf(instance), subgroups.single().contextIds)
            assertEquals(listOf(instance), backend.listContexts(team))
            assertEquals(listOf(AppContextEntry(instance, "board")), backend.listContextEntries(team))
            assertTrue(backend.isMember(instance))

            backend.setContextName(team, instance, "Q3")
            assertEquals("Q3", backend.contextMetadata(team, instance)?.name)
            backend.removeContext(team, instance)
            backend.leaveSubgroup(team)
            backend.deleteSubgroup(team)
            backend.leaveNamespace(founded.orgId)
        }

    @Test
    fun `the old contract names are the current ones`() {
        val contract: ContextContract = SignedOutContextContract
        assertEquals(SignedOutInstanceContract, contract)
        val bound: ContextContractCalling = contract.bound("app")
        assertTrue(bound is BoundContextContract)
    }

    @Test
    fun `an invitation and a joined organization answer their old fields`() {
        val invitation = OrgInvitation("org1", "inv_abc", "app1")
        assertEquals("org1", invitation.namespaceId)
        assertEquals("app1", invitation.contextId)
        assertEquals("org1", AppJoinedNamespace("org1").namespaceId)
        assertEquals("app", AppContextEvent("app", "k").contextId)
    }

    @Test
    fun `MANAGE_APPLICATION is MANAGE_PACKAGE`() {
        assertEquals(OrgCapabilities.MANAGE_PACKAGE, OrgCapabilities.MANAGE_APPLICATION)
        assertEquals(OrgCapabilities.of("MANAGE_PACKAGE"), OrgCapabilities.of("MANAGE_APPLICATION"))
    }
}
