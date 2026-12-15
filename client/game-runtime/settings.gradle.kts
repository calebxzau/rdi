plugins {
    id("org.gradle.toolchains.foojay-resolver-convention") version "1.0.0"
}

rootProject.name = "game-runtime"
include(":forgeguard")
project(":forgeguard").projectDir = file("../../mc/forgeguard")
