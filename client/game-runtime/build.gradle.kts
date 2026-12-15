import groovy.json.JsonOutput
import java.util.zip.ZipFile

plugins { base }
repositories { mavenCentral() }

apply(from = "../gradle/target-platform.gradle.kts")
val zstdClassifier = extra["zstdClassifier"] as String
val platform = extra["rdiTargetPlatform"] as String
val mediaName = "rdi-media-$platform.jar"
val mediaJar = file(providers.gradleProperty("rdi.media.jar")
    .getOrElse("../../common/media-rs/build/$mediaName"))
val library = when (platform) {
    "windows-x64" -> "rdi_media.dll"
    "linux-x64" -> "librdi_media.so"
    "macos-arm64" -> "librdi_media.dylib"
    else -> error("不支持的平台$platform")
}

val jars = configurations.create("gameJars") {
    isCanBeConsumed = false
    isTransitive = false
}
dependencies {
    add(jars.name, "com.github.luben:zstd-jni:1.5.7-23:$zstdClassifier")
    add(jars.name, files(mediaJar))
    add(jars.name, project(":forgeguard"))
}

val gameRuntime = tasks.register<Sync>("gameRuntime") {
    group = "distribution"
    description = "Export Zstd, the Rust media archive and Forgeguard for Minecraft."
    val output = layout.buildDirectory.dir("game-runtime")
    val archive = mediaJar
    val target = platform
    val expectedName = mediaName
    val entry = "media/$target/$library"
    inputs.file(archive)
    inputs.property("mediaPlatform", target)
    from(jars)
    into(output)
    duplicatesStrategy = DuplicatesStrategy.FAIL
    // Also remove stale jars from other platforms and previous schema versions.
    outputs.upToDateWhen { false }
    doFirst {
        require(archive.name == expectedName) { "目标平台需要$expectedName" }
        ZipFile(archive).use { zip ->
            val libraries = zip.entries().asSequence().filter {
                it.name.substringAfterLast('.') in setOf("dll", "so", "dylib")
            }.toList()
            check(libraries.singleOrNull()?.let { it.name == entry && it.size > 0 } == true) {
                "$expectedName 应只包含一个动态库 $entry"
            }
        }
    }
    doLast {
        val dir = output.get().asFile
        val names = dir.listFiles().orEmpty().map { it.name }
        check(names.size == 3 && expectedName in names && "forgeguard.jar" in names) {
            "Unexpected game runtime files $names"
        }
        // Slint extracts the library and passes its path to JNI outside the JVM classpath.
        val manifest = linkedMapOf(
            "schema" to 3,
            "zstd" to listOf(names.single { it.startsWith("zstd-jni-") }),
            "media" to listOf(expectedName),
            "mediaNative" to expectedName,
            "mediaPlatform" to target,
            "mediaAbi" to 2,
            "forgeguard" to "forgeguard.jar",
        )
        dir.resolve("manifest.json").writeText(JsonOutput.toJson(manifest) + "\n")
    }
}

tasks.assemble { dependsOn(gameRuntime) }

tasks.check {
    dependsOn(gameRuntime)
    val output = layout.buildDirectory.dir("game-runtime")
    val expectedPlatform = platform
    val expectedZstd = zstdClassifier
    doLast {
        val dir = output.get().asFile
        val manifest = groovy.json.JsonSlurper().parse(dir.resolve("manifest.json")) as Map<*, *>
        check(manifest["schema"] == 3 && "kotlin" !in manifest && manifest["mediaAbi"] == 2)
        check(manifest["mediaPlatform"] == expectedPlatform)
        val media = "rdi-media-$expectedPlatform.jar"
        check(manifest["media"] == listOf(media) && manifest["mediaNative"] == media)
        val zstd = (manifest["zstd"] as List<*>).single().toString()
        check(zstd.endsWith("-$expectedZstd.jar"))
        check(dir.list().orEmpty().toSet() == setOf(media, zstd, manifest["forgeguard"], "manifest.json"))
    }
}
