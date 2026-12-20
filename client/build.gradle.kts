plugins {
    base
    alias(libs.plugins.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.serialization) apply false
}

tasks.check {
    dependsOn(":database:test", ":mod-catalog:test")
}
