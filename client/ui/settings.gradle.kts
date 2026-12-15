pluginManagement {
    repositories {
        mavenLocal()
        gradlePluginPortal()
        mavenCentral()
    }
}

plugins {
    id("org.gradle.toolchains.foojay-resolver-convention") version "1.0.0"
}

include(
    ":assets",
    ":assets:fonts",
    ":database",
    ":sqlite-natives",
    ":local-proxy-natives",
    ":client-store",
    ":client-core",
    ":misc",
    ":model",
    ":net",
    ":archive",
    ":anvilrw",
    ":blessing-skin",
    ":mediaproc",
    ":pack-proc",
    ":mod-catalog",
    ":mod-catalog-tools",
    ":mclaunch",
    ":mc-install",
    ":modpack-test",
    ":player-info",
    ":local-mc-proxy",
    ":mc-proxy"
)
project(":assets").projectDir = file("assets")
project(":database").projectDir = file("database")
project(":sqlite-natives").projectDir = file("sqlite-natives")
project(":local-proxy-natives").projectDir = file("local-proxy-natives")
project(":client-store").projectDir = file("client-store")
project(":client-core").projectDir = file("client-core")
project(":misc").projectDir = file("../../common/misc")
project(":model").projectDir = file("../../common/model")
project(":net").projectDir = file("../../common/net")
project(":archive").projectDir = file("../../common/archive")
project(":anvilrw").projectDir = file("../../common/anvilrw")
project(":blessing-skin").projectDir = file("blessing-skin")
project(":mediaproc").projectDir = file("../mediaproc")
project(":pack-proc").projectDir = file("../pack-proc")
project(":mod-catalog").projectDir = file("mod-catalog")
project(":mod-catalog-tools").projectDir = file("mod-catalog-tools")
project(":mclaunch").projectDir = file("../mclaunch")
project(":mc-install").projectDir = file("../mc-install")
project(":modpack-test").projectDir = file("../modpack-test")
project(":player-info").projectDir = file("../player-info")
project(":local-mc-proxy").projectDir = file("../local-mc-proxy")
project(":mc-proxy").projectDir = file("../../mc/proxy")

include(":ui-logic", ":ui-service")
