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
    implementation(project(":client-core"))
    implementation(libs.kotlinx.serialization.json)
    testImplementation(project(":ui-logic"))
    testImplementation(kotlin("test"))
}
tasks.withType<Test>().configureEach {
    useJUnitPlatform()
    workingDir = rootProject.projectDir
}

// The launcher, release script and platform CI all use build/game-runtime.
val forgeguardAgent = configurations.create("forgeguardAgent") {
    isCanBeConsumed = false
    isCanBeResolved = true
    isTransitive = false
}
dependencies { forgeguardAgent(project(":forgeguard")) }
tasks.register<JavaExec>("gameRuntime") {
    val mediaPlatform = providers.gradleProperty("rdi.targetPlatform").getOrElse("windows-x64")
    val mediaJar = file(providers.gradleProperty("rdi.media.jar")
        .getOrElse("../../../common/media-rs/build/rdi-media-$mediaPlatform.jar"))
    group = "rdi"
    description = "Writes build/game-runtime: zstd-jni, rdi_media and Forgeguard jars plus manifest.json."
    val output = layout.buildDirectory.dir("game-runtime")
    // A plain file collection, because the configuration cache cannot store a Configuration.
    val agent = files(forgeguardAgent)
    classpath = sourceSets.main.get().runtimeClasspath
    mainClass.set("calebxzau.rdi.service.GameRuntimeExportKt")
    inputs.files(agent)
    inputs.file(mediaJar)
    inputs.property("mediaPlatform", mediaPlatform)
    outputs.dir(output)
    argumentProviders.add(CommandLineArgumentProvider {
        listOf(output.get().asFile.absolutePath, agent.singleFile.absolutePath, mediaJar.absolutePath, mediaPlatform)
    })
}
