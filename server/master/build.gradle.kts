import com.github.jengelman.gradle.plugins.shadow.tasks.ShadowJar
import java.io.OutputStream
import java.security.DigestInputStream
import java.security.MessageDigest
import java.util.HexFormat
import org.gradle.api.file.DuplicatesStrategy
import org.gradle.api.tasks.JavaExec
import org.gradle.api.tasks.testing.Test
import sun.jvmstat.monitor.MonitoredVmUtil.mainClass

plugins {
    application
    idea
    alias(libs.plugins.kotlin.jvm)
    alias(libs.plugins.kotlin.serialization)
    alias(libs.plugins.shadow)
}

group = "calebxzhou.rdi"
version = "1.0-SNAPSHOT"
idea {
    module {
        excludeDirs = excludeDirs + file("run") + file("logs")
    }
}
repositories {
    mavenLocal()
    mavenCentral()
    maven {
        name = "Github Packages"
        url = uri("https://maven.pkg.github.com/")
    }
}

dependencies {
    implementation(project(":misc"))
    implementation(project(":model"))
    implementation(project(":net"))
    implementation(project(":archive"))
    implementation(project(":anvilrw"))
    // Sync chunk backup (回档点) files, shared with the host mods; see the source dir below.
    implementation(libs.gson)
    implementation(libs.logback.classic)
    implementation(libs.bundles.ktor.server)
    implementation("io.netty:netty-tcnative-boringssl-static:${libs.versions.netty.tcnative.get()}:linux-x86_64")
    implementation(libs.bundles.ktor.client)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.tomlkt)
    implementation(libs.kotlin.logging.jvm)
    // Source: https://mvnrepository.com/artifact/org.mongodb/bson-kotlinx
    implementation(libs.mongodb.bson.kotlinx)
    implementation(libs.mongodb.driver.kotlin.coroutine)
    implementation(libs.knbt)
    implementation(libs.bundles.docker.java)
    implementation(libs.commons.compress)
    implementation(libs.bouncycastle.bcpkix)
    implementation(libs.jakarta.mail)
    implementation(libs.ip2region)
    implementation(libs.zstd.jni)
    implementation(libs.koin.core)
    implementation(libs.koin.ktor)
    implementation(libs.koin.logger.slf4j)
    implementation(libs.exposed.core)
    implementation(libs.exposed.jdbc)
    implementation(libs.hikari)
    implementation(libs.flyway.core)
    implementation(libs.flyway.postgresql)
    implementation(libs.postgresql)

    testImplementation(kotlin("test"))
    testImplementation(libs.mockk)
    testImplementation(libs.kotlinx.coroutines.test)
    testImplementation("io.ktor:ktor-server-test-host:${libs.versions.ktor.get()}")
    testImplementation(libs.testcontainers.postgresql)
    testImplementation(libs.testcontainers.junit.jupiter)
    testRuntimeOnly(libs.junit.jupiter.engine)
}

val shadowJar = tasks.named<ShadowJar>("shadowJar") {
    archiveFileName.set("ihq.jar")
    duplicatesStrategy = DuplicatesStrategy.INCLUDE
    mergeServiceFiles()
    filesNotMatching("META-INF/services/**") {
        duplicatesStrategy = DuplicatesStrategy.EXCLUDE
    }
}

tasks.register("buildFatJar") {
    group = "build"
    description = "Builds a combined JAR of project and runtime dependencies."
    dependsOn(shadowJar)
}

application {
    mainClass.set("calebxzhou.rdi.master.RDIKt")
}

val runDir = layout.projectDirectory.dir("run").asFile

kotlin {
    jvmToolchain(25)
    sourceSets.named("main") {
        kotlin.srcDir("../../mc/syncchunk/src/main/kotlin")
    }
}

tasks.named<Test>("test") {
    enabled = false
}

tasks.named<org.jetbrains.kotlin.gradle.tasks.KotlinCompile>("compileTestKotlin") {
    enabled = true
}

tasks.withType<Test>().configureEach {
    useJUnitPlatform()
    workingDir = runDir
    doFirst {
        workingDir.mkdirs()
    }
}

tasks.withType<JavaExec>().configureEach {
    workingDir = runDir
    doFirst {
        workingDir.mkdirs()
    }
}

tasks.register<Test>("modpackServiceTest") {
    group = "verification"
    description = "Runs focused Legacy ModpackService behavior tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzhou/rdi/master/service/ModpackService*Test.class")
    include("**/calebxzhou/rdi/master/service/host/HostControlServiceTest.class")
    include("**/calebxzhou/rdi/master/service/ModpackRoutesTest.class")
    include("**/calebxzhou/rdi/master/service/ModpackIncrementalTest.class")
    include("**/calebxzhou/rdi/master/service/ModpackParallelUploadServiceTest.class")
    include("**/calebxzhou/rdi/master/service/ModpackUploadTempStorageTest.class")
    systemProperty("net.bytebuddy.experimental", "true")
    useJUnitPlatform()
}

tasks.register<Test>("launcherUpdateTest") {
    group = "verification"
    description = "Runs the Slint launcher update store and /update2 route tests (J6b)."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzhou/rdi/master/service/LauncherReleaseStoreTest.class")
    include("**/calebxzhou/rdi/master/service/UiReleaseStoreTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("hostMemberTest") {
    group = "verification"
    description = "Runs focused host member admission and removal tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzhou/rdi/master/service/host/HostInitialMembersTest.class")
    include("**/calebxzhou/rdi/master/service/host/HostMemberRemovalTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("baseWorldTest") {
    group = "verification"
    description = "Runs focused BaseWorld persistence and route tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/service/baseworld/*Test.class")
    include("**/calebxzhou/rdi/master/service/host/HostInstallServiceTest.class")
    systemProperty("net.bytebuddy.experimental", "true")
    useJUnitPlatform()
}

tasks.register<Test>("hostWorldImportTest") {
    group = "verification"
    description = "Runs focused host world import tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/service/hostworldimport/*Test.class")
    include("**/calebxzau/rdi/server/service/player/*Test.class")
    useJUnitPlatform()
}

tasks.register<Test>("dmTicketTest") {
    group = "verification"
    description = "Runs focused DM ticket signing tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/service/dmticket/*Test.class")
    useJUnitPlatform()
}

tasks.register<Test>("gameNodeTest") {
    group = "verification"
    description = "Runs focused game node candidate tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/GameNodeCandidatePolicyTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("hostRouteAuthTest") {
    group = "verification"
    description = "Checks which room routes work without a login."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzhou/rdi/master/service/host/HostRouteAuthTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("hostRollbackTest") {
    group = "verification"
    description = "Runs focused host rollback (回档) tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/service/hostrollback/*Test.class")
    useJUnitPlatform()
}

tasks.register<Test>("hostWorldDownloadTest") {
    group = "verification"
    description = "Runs focused host save download (下载房间存档) tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/service/hostworlddownload/*Test.class")
    useJUnitPlatform()
}

tasks.register<Test>("gameStatusTest") {
    group = "verification"
    description = "Runs focused Minecraft server status listener tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/master/service/GameStatusServiceTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("uiReleaseTest") {
    group = "verification"
    description = "Runs focused UI library release storage tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzhou/rdi/master/service/UiReleaseStoreTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("gameLibSourceTest") {
    group = "verification"
    description = "Runs focused game library source (RDI download source) tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/service/gamelib/*Test.class")
    useJUnitPlatform()
}

tasks.register<Test>("mongoConfigTest") {
    group = "verification"
    description = "Runs focused MongoDB client configuration tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/server/infra/MongoClientConfigTest.class")
    useJUnitPlatform()
}

tasks.register<Test>("accountMirrorTest") {
    group = "verification"
    description = "Runs the focused PostgreSQL account mirror tests."
    dependsOn(tasks.named("testClasses"))
    testClassesDirs = sourceSets["test"].output.classesDirs
    classpath = sourceSets["test"].runtimeClasspath
    include("**/calebxzau/rdi/master/account/**/*Test.class")
    inputs.property("mirrorPort", providers.environmentVariable("RDI_MIRROR_TEST_PORT").orElse(""))
    useJUnitPlatform()
}
//
// tasks.register<Test>("modpack2RepositoryIntegrationTest") {
//    group = "verification"
//    description = "Runs the PostgreSQL18 Modpack2 repository integration tests."
//    dependsOn(tasks.named("testClasses"))
//    testClassesDirs = sourceSets["test"].output.classesDirs
//    classpath = sourceSets["test"].runtimeClasspath
//    include("**/calebxzau/rdi/server/modpack2/Modpack2RepoIntegrationTest.class")
//    useJUnitPlatform()
//}
//
//tasks.register<Test>("friendSystemTest") {
//    group = "verification"
//    description = "Runs focused friend/mail persistence contract tests."
//    dependsOn(tasks.named("testClasses"))
//    testClassesDirs = sourceSets["test"].output.classesDirs
//    classpath = sourceSets["test"].runtimeClasspath
//    include("**/calebxzau/rdi/server/friend/FriendPersistenceContractTest.class")
//    include("**/calebxzau/rdi/server/friend/FriendMailRepositoryIntegrationTest.class")
//    useJUnitPlatform()
//}
//
//tasks.register<Test>("modpack2ApiTest") {
//    group = "verification"
//    description = "Runs focused Modpack2 archive, storage, upload, and host download tests."
//    dependsOn(tasks.named("testClasses"))
//    testClassesDirs = sourceSets["test"].output.classesDirs
//    classpath = sourceSets["test"].runtimeClasspath
//    include("**/calebxzau/rdi/server/modpack2/Modpack2ArchiveIOTest.class")
//    include("**/calebxzau/rdi/server/modpack2/Modpack2ContentValidatorTest.class")
//    include("**/calebxzau/rdi/server/modpack2/Modpack2ManifestValidatorTest.class")
//    include("**/calebxzau/rdi/server/modpack2/Modpack2VersionStorageTest.class")
//    include("**/calebxzau/rdi/server/modpack/Modpack2RouteTest.class")
//    include("**/calebxzhou/rdi/master/service/ModpackParallelUploadServiceTest.class")
//    include("**/calebxzhou/rdi/master/service/host2/Host2ModDownloadServiceTest.class")
//    include("**/calebxzhou/rdi/master/service/host2/Host2ContentRulesTest.class")
//    useJUnitPlatform()
//}

tasks.register("出core") {
    val masterJar = layout.buildDirectory.file("libs/ihq.jar")
    dependsOn(tasks.named("buildFatJar"))

    doLast {
        val jarFile = masterJar.get().asFile
        if (!jarFile.exists()) {
            throw GradleException("未找到构建产物: $jarFile")
        }
        val key = System.getenv("RDI_DEPLOY_KEY") ?: File(System.getProperty("user.home"), ".ssh/rdi-deploy").path
        val host = System.getenv("RDI_DEPLOY_HOST") ?: "rdi-deploy@rdi6"
        require(host.matches(Regex("rdi-deploy@[A-Za-z0-9._:-]+"))) { "发布账号必须是rdi-deploy" }
        val ssh = listOf("ssh", "-T", "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "StrictHostKeyChecking=yes", "-i", key, "--", host)
        val hash = MessageDigest.getInstance("SHA-256")
        jarFile.inputStream().use { input ->
            DigestInputStream(input, hash).use { it.transferTo(OutputStream.nullOutputStream()) }
        }
        val target = HexFormat.of().formatHex(hash.digest())
        val status = ProcessBuilder(ssh + "master-status").redirectError(ProcessBuilder.Redirect.INHERIT).start()
        val lines = status.inputStream.bufferedReader().use { it.readLines() }
        check(status.waitFor() == 0) { "读取Master版本失败" }
        val current = lines.single { it.matches(Regex("live [0-9a-f]{64}")) }.substringAfter(" ")
        val stage = ProcessBuilder(ssh + listOf("master-stage", target)).inheritIO().redirectInput(jarFile)
        check(stage.start().waitFor() == 0) { "暂存Master失败" }
        val publish = ProcessBuilder(ssh + listOf("master-release", target, current)).inheritIO()
        check(publish.start().waitFor() == 0) { "发布Master失败" }
    }
}
tasks.test {
    testLogging.showStandardStreams = true
}
