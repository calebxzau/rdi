// Legacy data compatibility tests, shared client libraries and catalog tools.
plugins {
    base
    alias(libs.plugins.kotlin.jvm) apply false
    alias(libs.plugins.kotlin.serialization) apply false
}

tasks.check {
    dependsOn(":ui-service:test", ":ui-logic:test")
}
