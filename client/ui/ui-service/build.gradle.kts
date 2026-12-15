import org.jetbrains.kotlin.gradle.dsl.JvmTarget
plugins {
    `java-library`
    alias(libs.plugins.kotlin.jvm)
}
repositories { mavenCentral(); google(); mavenLocal() }
kotlin {
    jvmToolchain(libs.versions.java.get().toInt())
    compilerOptions {
        jvmTarget.set(JvmTarget.fromTarget(libs.versions.java.get()))
        optIn.add("kotlin.uuid.ExperimentalUuidApi")
    }
}
dependencies {
    testImplementation(project(":client-core"))
    testImplementation(libs.kotlinx.serialization.json)
    testImplementation(project(":ui-logic"))
    testImplementation(kotlin("test"))
}
tasks.withType<Test>().configureEach {
    useJUnitPlatform()
    workingDir = rootProject.projectDir
}
