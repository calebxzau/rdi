package calebxzau.rdi.server.account

import org.jetbrains.exposed.v1.core.ResultRow
import org.jetbrains.exposed.v1.core.Table
import org.jetbrains.exposed.v1.core.eq
import org.jetbrains.exposed.v1.core.java.javaUUID
import org.jetbrains.exposed.v1.core.and
import org.jetbrains.exposed.v1.core.inList
import org.jetbrains.exposed.v1.core.neq
import org.jetbrains.exposed.v1.jdbc.select
import calebxzhou.rdi.common.model.DEFAULT_SKIN_URL
import calebxzhou.rdi.common.model.RAccount
import org.bson.types.ObjectId
import java.util.UUID
import org.jetbrains.exposed.v1.jdbc.transactions.TransactionManager

/** Read-only projection. Keep credentials and QQ numbers out of legacy business objects. */
class PgAccountRepo {
    fun lockForBaseWorldCreate(ownerId: UUID): RAccount? {
        TransactionManager.current().exec(
            "SELECT pg_advisory_xact_lock(hashtextextended('baseworld:creator:' || ?::uuid::text, 0))",
            listOf(AccountTable.id.columnType to ownerId),
        ) { check(it.next()) }
        return findById(ownerId)
    }

    fun matches(account: AccountPrincipal): Boolean =
        AccountTable.select(AccountTable.id)
            .where { (AccountTable.id eq account.uuid) and (AccountTable.legacyOid eq account.legacyOid.toHexString()) }
            .any()

    fun findById(id: UUID): RAccount? =
        profiles().where { AccountTable.id eq id }.singleOrNull()?.profile()

    fun findByLegacyId(id: ObjectId): RAccount? =
        profiles().where { AccountTable.legacyOid eq id.toHexString() }.singleOrNull()?.profile()

    fun findByLegacyIds(ids: Collection<ObjectId>): List<RAccount> =
        profiles().where { AccountTable.legacyOid inList ids.map { it.toHexString() } }.map { it.profile() }

    fun findByIds(ids: Collection<UUID>): List<RAccount> =
        profiles().where { AccountTable.id inList ids }.map { it.profile() }

    fun findByNames(names: Collection<String>): List<RAccount> =
        profiles().where { AccountTable.name inList names }.map { it.profile() }

    fun findByQq(qq: String): RAccount? =
        profiles().where { AccountTable.qq eq qq }.singleOrNull()?.profile()

    fun findByMsids(ids: Collection<UUID>): List<RAccount> =
        profiles().where { AccountTable.msid inList ids }.map { it.profile() }

    fun uniqueSkins(): List<String> =
        AccountTable.select(AccountTable.skin)
            .where { AccountTable.skin neq DEFAULT_SKIN_URL }
            .withDistinct().limit(50).map { it[AccountTable.skin] }

    fun crashReportOwner(id: ObjectId): Pair<String, String>? =
        AccountTable.select(AccountTable.name, AccountTable.qq)
            .where { AccountTable.legacyOid eq id.toHexString() }
            .singleOrNull()?.let { it[AccountTable.name] to it[AccountTable.qq] }

    private fun profiles() = AccountTable.select(
        AccountTable.id, AccountTable.legacyOid, AccountTable.name, AccountTable.msid,
        AccountTable.isSlim, AccountTable.skin, AccountTable.cape,
    )

    private fun ResultRow.profile() = RAccount(
        _id = ObjectId(this[AccountTable.legacyOid]),
        name = this[AccountTable.name],
        pwd = "",
        qq = "",
        msid = this[AccountTable.msid],
        cloth = RAccount.Cloth(
            isSlim = this[AccountTable.isSlim],
            skin = this[AccountTable.skin],
            cape = this[AccountTable.cape]?.takeUnless { it == "null" },
        ),
        uuid = this[AccountTable.id],
    )
}

private object AccountTable : Table("account") {
    val id = javaUUID("id")
    val name = text("name")
    val legacyOid = varchar("legacy_oid", 24)
    val qq = text("qq")
    val msid = javaUUID("msid").nullable()
    val isSlim = bool("is_slim")
    val skin = text("skin")
    val cape = text("cape").nullable()

    override val primaryKey = PrimaryKey(id)
}
