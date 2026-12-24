package calebxzau.rdi.server.service.dmticket

import calebxzhou.rdi.master.AppConfig
import net.peanuuutz.tomlkt.Toml
import kotlin.test.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class DmListConfigTest {
    @Test
    fun oldConfigurationsKeepAutomaticListingEnabled() {
        val config = Toml.decodeFromString(AppConfig.serializer(), "[dmTicket]\nkeyId = \"1\"")
        assertTrue(config.dmTicket.listEnabled)
    }

    @Test
    fun maintenanceCanPauseAutomaticListing() {
        val config = Toml.decodeFromString(AppConfig.serializer(), "[dmTicket]\nlistEnabled = false")
        assertFalse(config.dmTicket.listEnabled)
    }
}
