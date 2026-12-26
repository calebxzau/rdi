package calebxzhou.rdi.master.service

import calebxzhou.rdi.common.exception.RequestError
import calebxzhou.rdi.common.model.RAccount
import calebxzhou.rdi.common.util.getDateTimeNow
import calebxzhou.rdi.master.CRASH_REPORT_DIR
import calebxzhou.rdi.master.exception.ParamError
import calebxzhou.rdi.master.infra.postgres.DatabaseProvider
import calebxzhou.rdi.master.net.*
import calebxzau.rdi.server.account.AccountPrincipal
import calebxzau.rdi.server.account.PgAccountRepo
import calebxzau.rdi.server.service.player.PlayerLookupService
import io.ktor.server.application.ApplicationCall
import io.ktor.server.auth.authenticate
import io.ktor.server.request.receive
import io.ktor.server.response.respondText
import io.ktor.http.ContentType
import io.ktor.server.routing.*
import org.bson.types.ObjectId
import java.io.File
import java.util.UUID

fun Route.playerRoutes() {
    route("/player") {
        route("/{uid}") {
            get("/name") {
                val uid = ObjectId(param("uid"))
                val name = PlayerService.getName(uid) ?: "【玩家不存在】"
                response(data = name)
            }
            get("/skin") {
                val uidParam = param("uid")
                val uid = ObjectId(uidParam)
                val cloth = PlayerService.getSkin(uid)
                response(data = cloth)
            }
            get("/info") {
                val uid = ObjectId(param("uid"))
                val info = PlayerService.getInfo(uid)
                response(data = info)
            }
        }
        get("/unique-skin-list"){
            response(data = PlayerService.uniqueSkinList())
        }
        get("/infos") {
            paramNull("ids")?.split("\n")?.map { ObjectId(it) }?.let { ids ->
                val infos = PlayerService.getInfoByIds(ids)
                response(data = infos)
                return@get
            }
            paramNull("names")?.split("\n")?.let { names ->
                val infos = PlayerService.getInfoByNames(names)
                response(data = infos)
                return@get
            }
            paramNull("uuids")?.split("\n")?.map { it.toUuidParam() }?.let { uuids ->
                response(data = PlayerService.getByUuids(uuids).map { it.dto })
                return@get
            }
            response(data = emptyList<RAccount.Dto>())
        }
        post("/login") {
            call.respondText(
                """{"code":-1,"msg":"当前启动器版本过旧，请等待更新完成后重启启动器。若无法自动更新，请下载最新版覆盖安装到原目录。","data":null}""",
                ContentType.Application.Json,
            )
        }
        post("/crash-report") {
            val uid = ObjectId(param("uid"))
            val report = param("report")
            PlayerService.saveCrashReport(uid, report)
            ok()
        }

        authenticate("auth-jwt") {
            get("/by-qq/{qq}") {
                response(data = PlayerService.lookups.byQq(uid, param("qq")))
            }
            post("/msid-match") {
                response(data = PlayerService.lookups.msidMatch(call.receive<List<String>>().map { it.toUuidParam() }))
            }
        }
    }
}

private fun String.toUuidParam(): java.util.UUID =
    runCatching { java.util.UUID.fromString(this) }.getOrElse { throw ParamError("UUID格式不正确") }

suspend fun ApplicationCall.player(): RAccount = PlayerService.getById(uid) ?: throw RequestError("用户不存在")

object PlayerService {
    private lateinit var database: DatabaseProvider
    private lateinit var accounts: PgAccountRepo

    fun configure(database: DatabaseProvider, accounts: PgAccountRepo) {
        this.database = database
        this.accounts = accounts
    }

    val lookups = PlayerLookupService(::getByQQ, ::getByMsids)

    suspend fun matches(account: AccountPrincipal): Boolean = database.transaction { accounts.matches(account) }

    suspend fun getByQQ(qq: String): RAccount? = database.transaction { accounts.findByQq(qq) }

    suspend fun getByName(name: String): RAccount? =
        database.transaction { accounts.findByNames(listOf(name)).singleOrNull() }

    suspend fun getByMsid(msid: UUID): RAccount? = getByMsids(listOf(msid)).singleOrNull()

    suspend fun getByMsids(msids: Collection<UUID>): List<RAccount> =
        database.transaction { accounts.findByMsids(msids.distinct()) }

    suspend fun getById(id: ObjectId): RAccount? = database.transaction { accounts.findByLegacyId(id) }

    suspend fun getByUuid(uuid: UUID): RAccount? = database.transaction { accounts.findById(uuid) }

    suspend fun getByUuids(uuids: Collection<UUID>): List<RAccount> =
        if (uuids.isEmpty()) emptyList() else database.transaction { accounts.findByIds(uuids.distinct()) }

    suspend fun getByIds(uids: Collection<ObjectId>): List<RAccount> =
        if (uids.isEmpty()) emptyList() else database.transaction { accounts.findByLegacyIds(uids.distinct()) }

    suspend fun getName(uid: ObjectId): String? = getById(uid)?.name

    suspend fun List<ObjectId>.getPlayerNames(): Map<ObjectId, String> {
        val names = getByIds(this).associate { it._id to it.name }
        return associateWith { names[it] ?: "未知" }
    }

    suspend fun uniqueSkinList(): List<String> = database.transaction { accounts.uniqueSkins() }

    suspend fun getSkin(uid: ObjectId): RAccount.Cloth = getById(uid)?.cloth ?: RAccount.Cloth()

    suspend fun getInfo(uid: ObjectId): RAccount.Dto = getById(uid)?.dto ?: RAccount.DEFAULT.dto

    suspend fun getByNames(names: List<String>): List<RAccount> =
        if (names.isEmpty()) emptyList() else database.transaction { accounts.findByNames(names.distinct()) }

    suspend fun getInfoByNames(names: List<String>): List<RAccount.Dto> {
        val profiles = getByNames(names).associateBy { it.name }
        return names.map { profiles[it]?.dto ?: RAccount.DEFAULT.dto }
    }

    suspend fun getInfoByIds(uids: List<ObjectId>): List<RAccount.Dto> {
        val profiles = getByIds(uids).associateBy { it._id }
        return uids.map { profiles[it]?.dto ?: RAccount.DEFAULT.dto }
    }

    suspend fun saveCrashReport(uid: ObjectId, report: String) {
        val (name, qq) = database.transaction { accounts.crashReportOwner(uid) } ?: ("未知" to "0")
        val fileName = "${name}-${qq}-${getDateTimeNow("yyyyMMdd-HHmmss")}.txt"
        File(CRASH_REPORT_DIR, fileName).writeText(report)
    }
}
