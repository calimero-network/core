package com.calimero.mero.testkit

import com.calimero.mero.app.AppFoundedOrganization
import com.calimero.mero.app.AppInstanceEntry
import com.calimero.mero.app.AppInstanceEvent
import com.calimero.mero.app.AppJoinedOrganization
import com.calimero.mero.app.AppMember
import com.calimero.mero.app.AppMetadata
import com.calimero.mero.app.GovernanceMemberRole
import com.calimero.mero.app.InstanceContract
import com.calimero.mero.app.MeroInstanceBackend
import com.calimero.mero.app.OrgInvitation
import com.calimero.mero.app.Organization
import com.calimero.mero.app.SignedOutException
import com.calimero.mero.app.SignedOutInstanceContract
import com.calimero.mero.app.Team
import kotlinx.coroutines.channels.SendChannel
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull

// In-memory stand-ins for an app's signed-in session, so an app's view models are unit-testable
// with no cluster and no passkey. (Swift MeroKitTestSupport `InMemoryAppBackend` /
// `RecordingInstanceContract`.)

/** One contract call a [RecordingInstanceContract] saw. */
data class RecordedContractCall(
    val path: Path,
    val instanceId: String,
    val method: String,
    val args: JsonElement,
) {
    enum class Path { QUERY, EXECUTE }
}

/**
 * A [InstanceContract] that records every call and answers from [handler] (`null` by default).
 * Script the app's contract in the handler, by method.
 */
class RecordingInstanceContract(
    @Volatile var handler: (RecordedContractCall) -> JsonElement? = { JsonNull },
) : InstanceContract {
    private val recorded = mutableListOf<RecordedContractCall>()

    /** Every call so far, in order. */
    val calls: List<RecordedContractCall> get() = synchronized(recorded) { recorded.toList() }

    /** The calls to [method]. */
    fun calls(method: String): List<RecordedContractCall> = calls.filter { it.method == method }

    fun reset() = synchronized(recorded) { recorded.clear() }

    override suspend fun query(
        instanceId: String,
        method: String,
        args: JsonElement,
    ): JsonElement? = record(RecordedContractCall(RecordedContractCall.Path.QUERY, instanceId, method, args))

    override suspend fun execute(
        instanceId: String,
        method: String,
        args: JsonElement,
    ): JsonElement? = record(RecordedContractCall(RecordedContractCall.Path.EXECUTE, instanceId, method, args))

    private fun record(call: RecordedContractCall): JsonElement? {
        synchronized(recorded) { recorded += call }
        return handler(call)
    }
}

/**
 * A [MeroInstanceBackend] that keeps its organizations, teams, instances and memberships in memory,
 * and whose contract is a [RecordingInstanceContract].
 *
 * It behaves like a Calimero 1.0 cluster as far as a view model can tell: founding adds an organization, creating a
 * team or an instance adds it (the creator is a member of an instance it creates), joining a
 * instance makes the account a member, and redeeming an invitation adds the organization. Names and members behave the same way: the founder or creator
 * of a group is its `Admin`, a joiner a `Member`; leaving or deleting takes the instances with it. Seed state with [organizations],
 * [teams], [members], [instanceNames] and [groupMembers]; make every
 * admin-side call fail with [failure]; push live events with [emit] (to streams being collected:
 * [subscriberCount] says how many). [log] lists what was asked, in order.
 */
@Suppress("TooManyFunctions")
class InMemoryAppBackend(
    override val account: String = "ab".repeat(32),
    val recording: RecordingInstanceContract = RecordingInstanceContract(),
) : MeroInstanceBackend {
    private val lock = Any()
    private var next = 0
    private val streams = mutableListOf<Pair<String, SendChannel<AppInstanceEvent>>>()
    private val asked = mutableListOf<String>()
    private val teamsCreatedOpen = mutableSetOf<String>()
    private val instanceInitArgs = mutableMapOf<String, JsonElement>()
    private val groupData = mutableMapOf<String, Map<String, String>>()

    @Volatile override var hasRelay: Boolean = true

    @Volatile override var canSubscribe: Boolean = true

    /** The application a founded or joined organization runs. */
    @Volatile var applicationId: String = "ap".repeat(32)

    /** Thrown by every call but [events] and the contract while set. */
    @Volatile var failure: Throwable? = null

    /** What [foundOrganization] reports about hosting. */
    @Volatile var haEnabled: Boolean = true

    /** The node [joinOrganization] reports. */
    @Volatile var joinRelayUrl: String = "https://relay.test"

    /** The organizations the account is in. */
    var organizations: List<Organization> = emptyList()
        get() = synchronized(lock) { field }
        set(value) = synchronized(lock) { field = value }

    /** Teams by organization id. */
    var teams: Map<String, List<Team>> = emptyMap()
        get() = synchronized(lock) { field }
        set(value) = synchronized(lock) { field = value }

    /** Instances directly in a group that is not a listed team (an organization's root), by group id. */
    var rootInstances: Map<String, List<String>> = emptyMap()
        get() = synchronized(lock) { field }
        set(value) = synchronized(lock) { field = value }

    /** The instances the account is a member of. */
    var members: Set<String> = emptySet()
        get() = synchronized(lock) { field }
        set(value) = synchronized(lock) { field = value }

    /** Instance names (instance metadata), by instance id. */
    var instanceNames: Map<String, String> = emptyMap()
        get() = synchronized(lock) { field }
        set(value) = synchronized(lock) { field = value }

    /** The members of each organization and team, by group id. */
    var groupMembers: Map<String, List<AppMember>> = emptyMap()
        get() = synchronized(lock) { field }
        set(value) = synchronized(lock) { field = value }

    /** The teams created open. */
    val publicTeams: Set<String> get() = synchronized(lock) { teamsCreatedOpen.toSet() }

    /** The `initArgs` each created instance was given, by instance id. */
    val initArgs: Map<String, JsonElement> get() = synchronized(lock) { instanceInitArgs.toMap() }

    /** What was asked, in order: `"foundOrganization Team"`, `"joinInstance <id>"`, ... */
    val log: List<String> get() = synchronized(lock) { asked.toList() }

    /** How many [events] streams are being collected. */
    val subscriberCount: Int get() = synchronized(lock) { streams.size }

    /** [recording], or [SignedOutInstanceContract] while [hasRelay] is false. */
    override val contract: InstanceContract get() = if (hasRelay) recording else SignedOutInstanceContract

    // ---- MeroInstanceBackend ------------------------------------------------------------------

    override suspend fun listOrganizations(): List<Organization> = step("listOrganizations") { organizations }

    override suspend fun listTeams(orgId: String): List<Team> = step("listTeams $orgId") { teams[orgId].orEmpty() }

    override suspend fun listInstances(groupId: String): List<String> = step("listInstances $groupId") { instancesIn(groupId) }

    override suspend fun isMember(instanceId: String): Boolean = step("isMember $instanceId") { instanceId in members }

    override suspend fun joinInstance(instanceId: String) = step("joinInstance $instanceId") { members = members + instanceId }

    override suspend fun foundOrganization(name: String): AppFoundedOrganization =
        step("foundOrganization $name") {
            if (!hasRelay) throw SignedOutException("foundOrganization")
            val id = mint("aa")
            organizations = organizations + Organization(id, name, applicationId, memberCount = 1)
            groupMembers = groupMembers + (id to listOf(AppMember(account, GovernanceMemberRole.Admin.name)))
            AppFoundedOrganization(id, haEnabled, if (haEnabled) null else "not hosted (fake)")
        }

    override suspend fun createTeam(
        orgId: String,
        name: String,
        isPublic: Boolean,
    ): String =
        step("createTeam $orgId $name ${if (isPublic) "open" else "restricted"}") {
            val id = mint("bb")
            teams = teams + (orgId to teams[orgId].orEmpty() + Team(id, name, emptyList(), isPublic))
            if (isPublic) teamsCreatedOpen += id
            groupMembers = groupMembers + (id to listOf(AppMember(account, GovernanceMemberRole.Admin.name)))
            id
        }

    override suspend fun createInstance(
        groupId: String,
        applicationId: String,
        name: String,
        initArgs: JsonElement,
    ): String =
        step("createInstance $groupId $applicationId $name") {
            val id = mint("cc")
            var placed = false
            teams =
                teams.mapValues { (_, list) ->
                    list.map { if (it.groupId == groupId) it.copy(instanceIds = it.instanceIds + id).also { placed = true } else it }
                }
            if (!placed) rootInstances = rootInstances + (groupId to rootInstances[groupId].orEmpty() + id)
            members = members + id
            instanceInitArgs[id] = initArgs
            instanceNames = instanceNames + (id to name)
            id
        }

    override suspend fun createInvitation(orgId: String): OrgInvitation = step("createInvitation $orgId") { invitation(orgId) }

    override suspend fun joinOrganization(
        orgId: String,
        invitation: OrgInvitation,
    ): AppJoinedOrganization =
        step("joinOrganization $orgId") {
            if (organizations.none { it.id == orgId }) organizations = organizations + Organization(orgId, null, applicationId)
            if (groupMembers[orgId].orEmpty().none { it.identity == account }) {
                groupMembers = groupMembers + (orgId to groupMembers[orgId].orEmpty() + AppMember(account, GovernanceMemberRole.Member.name))
            }
            hasRelay = true
            AppJoinedOrganization(orgId, published = true, relayUrl = joinRelayUrl)
        }

    // ---- names ---------------------------------------------------------------------------

    override suspend fun listInstanceEntries(groupId: String): List<AppInstanceEntry> =
        step("listInstanceEntries $groupId") { instancesIn(groupId).map { AppInstanceEntry(it, instanceNames[it]) } }

    /** Null for a group this backend does not know. */
    override suspend fun groupMetadata(groupId: String): AppMetadata? =
        step("groupMetadata $groupId") {
            val organization = organizations.firstOrNull { it.id == groupId }
            val team = teams.values.flatten().firstOrNull { it.groupId == groupId }
            when {
                organization != null -> AppMetadata(organization.name, groupData[groupId].orEmpty())
                team != null -> AppMetadata(team.name, groupData[groupId].orEmpty())
                else -> null
            }
        }

    override suspend fun instanceMetadata(
        groupId: String,
        instanceId: String,
    ): AppMetadata? = step("instanceMetadata $groupId $instanceId") { instanceNames[instanceId]?.let { AppMetadata(it) } }

    /** Renames the organization or team in the listings; throws [IllegalArgumentException] for an unknown group. */
    override suspend fun setGroupName(
        groupId: String,
        name: String,
    ) = step("setGroupName $groupId $name") {
        val inOrganizations = organizations.any { it.id == groupId }
        val inTeams = teams.values.flatten().any { it.groupId == groupId }
        require(inOrganizations || inTeams) { "no group $groupId" }
        organizations = organizations.map { if (it.id == groupId) it.copy(name = name) else it }
        teams = teams.mapValues { (_, list) -> list.map { if (it.groupId == groupId) it.copy(name = name) else it } }
    }

    override suspend fun setInstanceName(
        groupId: String,
        instanceId: String,
        name: String,
    ) = step("setInstanceName $groupId $instanceId $name") { instanceNames = instanceNames + (instanceId to name) }

    // ---- leaving and deleting ------------------------------------------------------------

    /** Drops the organization, its teams and the account's instances in them. */
    override suspend fun leaveOrganization(orgId: String) =
        step("leaveOrganization $orgId") {
            organizations = organizations.filter { it.id != orgId }
            teams[orgId].orEmpty().forEach { team ->
                members = members - team.instanceIds.toSet()
                dropMember(account, team.groupId)
            }
            members = members - rootInstances[orgId].orEmpty().toSet()
            teams = teams - orgId
            dropMember(account, orgId)
        }

    /** The team stays listed (it may be open); the account is no longer in it or its instances. */
    override suspend fun leaveTeam(groupId: String) =
        step("leaveTeam $groupId") {
            members = members - instancesIn(groupId).toSet()
            dropMember(account, groupId)
        }

    override suspend fun deleteTeam(groupId: String) =
        step("deleteTeam $groupId") {
            members = members - instancesIn(groupId).toSet()
            teams = teams.mapValues { (_, list) -> list.filter { it.groupId != groupId } }
            groupMembers = groupMembers - groupId
            teamsCreatedOpen -= groupId
        }

    override suspend fun removeInstance(
        groupId: String,
        instanceId: String,
    ) = step("removeInstance $groupId $instanceId") {
        teams =
            teams.mapValues { (_, list) ->
                list.map { if (it.groupId == groupId) it.copy(instanceIds = it.instanceIds - instanceId) else it }
            }
        rootInstances[groupId]?.let { rootInstances = rootInstances + (groupId to it - instanceId) }
        members = members - instanceId
    }

    // ---- members -------------------------------------------------------------------------

    override suspend fun listMembers(groupId: String): List<AppMember> = step("listMembers $groupId") { groupMembers[groupId].orEmpty() }

    /** Throws [IllegalArgumentException] for someone who is not a member. */
    override suspend fun setMemberRole(
        groupId: String,
        identity: String,
        role: GovernanceMemberRole,
    ) = step("setMemberRole $groupId $identity ${role.name}") {
        val list = groupMembers[groupId].orEmpty()
        require(list.any { it.identity == identity }) { "$identity is not a member of $groupId" }
        groupMembers = groupMembers + (groupId to list.map { if (it.identity == identity) it.copy(role = role.name) else it })
    }

    override suspend fun removeMember(
        groupId: String,
        identity: String,
    ) = step("removeMember $groupId $identity") { dropMember(identity, groupId) }

    override suspend fun setMemberName(
        groupId: String,
        name: String,
    ) = step("setMemberName $groupId $name") {
        val list = groupMembers[groupId].orEmpty()
        val updated =
            if (list.any { it.identity == account }) {
                list.map { if (it.identity == account) it.copy(name = name) else it }
            } else {
                list + AppMember(account, GovernanceMemberRole.Member.name, name)
            }
        groupMembers = groupMembers + (groupId to updated)
    }

    override fun events(instanceId: String): Flow<AppInstanceEvent> {
        if (!canSubscribe) return emptyFlow()
        return callbackFlow {
            val entry = instanceId to channel
            synchronized(lock) { streams += entry }
            awaitClose { synchronized(lock) { streams -= entry } }
        }
    }

    // ---- driving it ----------------------------------------------------------------------

    /** Deliver [event] to every [events] stream being collected for its instance. */
    fun emit(event: AppInstanceEvent) {
        val targets = synchronized(lock) { streams.filter { it.first == event.instanceId }.map { it.second } }
        targets.forEach { it.trySend(event) }
    }

    /** End every [events] stream being collected, with [error] when given. */
    fun finishEvents(error: Throwable? = null) {
        val targets = synchronized(lock) { streams.map { it.second } }
        targets.forEach { it.close(error) }
    }

    // ---- plumbing --------------------------------------------------------------------------

    private fun instancesIn(groupId: String): List<String> =
        teams.values
            .flatten()
            .firstOrNull { it.groupId == groupId }
            ?.instanceIds ?: rootInstances[groupId].orEmpty()

    private fun dropMember(
        identity: String,
        groupId: String,
    ) {
        groupMembers[groupId]?.let { list -> groupMembers = groupMembers + (groupId to list.filter { it.identity != identity }) }
    }

    private fun mint(prefix: String): String {
        next += 1
        val digits = next.toString(HEX_RADIX)
        return prefix + "0".repeat(ID_LENGTH - prefix.length - digits.length) + digits
    }

    private fun <T> step(
        entry: String,
        body: () -> T,
    ): T =
        synchronized(lock) {
            asked += entry
            failure?.let { throw it }
            body()
        }

    companion object {
        private const val HEX_RADIX = 16
        private const val ID_LENGTH = 64

        /** An invite to [orgId] shaped like a real one (its token is made up). */
        fun invitation(orgId: String): OrgInvitation = OrgInvitation(orgId, "inv_fake-$orgId")
    }
}
