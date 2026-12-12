package calebxzau.rdi.server.infra

import calebxzau.rdi.server.account.AccountMirrorService
import calebxzau.rdi.server.account.PgAccountRepo
import calebxzau.rdi.server.service.baseworld.BaseWorldService
import calebxzau.rdi.server.service.baseworld.PgBaseWorldRepo
import calebxzau.rdi.server.service.hostworldimport.HostWorldImportService
import calebxzhou.rdi.master.CONF
import calebxzhou.rdi.master.DB
import calebxzhou.rdi.master.infra.postgres.DatabaseProvider
import calebxzhou.rdi.master.lgr
import calebxzhou.rdi.master.service.PlayerService
import io.ktor.server.application.Application
import io.ktor.server.application.ApplicationStopping
import io.ktor.server.application.install
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.koin.dsl.module
import org.koin.ktor.ext.getKoin
import org.koin.ktor.plugin.Koin
import org.koin.logger.slf4jLogger

fun Application.configurePostgresServices() {
    val databaseProvider = DatabaseProvider(CONF.postgres)
    install(Koin) {
        slf4jLogger()
        modules(
            postgresModule(databaseProvider)
        )
    }

    val koin = getKoin()
    val accountMirrorService = koin.get<AccountMirrorService>()
    val baseWorldService = koin.get<BaseWorldService>()
    val hostWorldImportService = koin.get<HostWorldImportService>()
    PlayerService.configureAccountMirror(accountMirrorService)
    val worker = launch(Dispatchers.IO) {
        var recoveryStarted = false
        var lastScan: kotlin.time.TimeMark? = null
        while (isActive) {
            try {
                databaseProvider.checkReady()
                if (!recoveryStarted) {
                    baseWorldService.startRecovery()
                    try {
                        accountMirrorService.ensureQueueIndex()
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (error: Exception) {
                        lgr.warn(error) { "Account mirror queue will run without a due index" }
                    }
                    recoveryStarted = true
                }
                accountMirrorService.retryPending(PlayerService::getById)
                if (lastScan == null || lastScan.elapsedNow().inWholeHours >= 1) {
                    val summary = accountMirrorService.scan(PlayerService.accountCol.find()).getOrThrow()
                    lgr.info { "Account mirror full scan $summary" }
                    lastScan = kotlin.time.TimeSource.Monotonic.markNow()
                }
                delay(2000)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                lgr.error(error) { "PostgreSQL or account mirror unavailable, retrying in 15s" }
                delay(15000)
            }
        }
    }
    hostWorldImportService.startRecovery()

    monitor.subscribe(ApplicationStopping) {
        runBlocking {
            worker.cancelAndJoin()
            baseWorldService.shutdown()
            hostWorldImportService.shutdown()
        }
        databaseProvider.close()
    }
}

private fun postgresModule(databaseProvider: DatabaseProvider) = module {
    single { databaseProvider }
    single { PgAccountRepo() }
    single { PgBaseWorldRepo() }
    single { BaseWorldService(get(), get(), accounts = get()) }
    single { AccountMirrorService(get(), get()) { DB.getCollection("account_mirror_pending") } }
    single { HostWorldImportService() }
}
