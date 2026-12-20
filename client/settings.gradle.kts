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

rootProject.name = "client-libraries"

include(
    ":assets",
    ":database",
    ":sqlite-natives",
    ":mediaproc",
    ":pack-proc",
    ":mod-catalog",
    ":mod-catalog-tools",
    ":mclaunch",
    ":mc-install",
    ":modpack-test",
    ":player-info",
    ":local-mc-proxy",
)

for (name in listOf("misc", "model", "net", "archive", "anvilrw")) {
    include(":${name}")
    project(":${name}").projectDir = file("../common/${name}")
}
include(":mc-proxy")
project(":mc-proxy").projectDir = file("../mc/proxy")
