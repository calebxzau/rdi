import groovy.json.JsonOutput

plugins { base }
repositories { mavenCentral() }

apply(from = "../gradle/target-platform.gradle.kts")
apply(from = "../gradle/ffmpeg-natives.gradle.kts")
val zstdClassifier = extra["zstdClassifier"] as String
val ffmpegClassifier = extra["ffmpegClassifier"] as String
val ffmpegNativesJar = extra["ffmpegNativesJar"] as File

// Keep the game classpath independent of the launcher's own dependencies.
val jars = configurations.create("gameJars") {
    isCanBeConsumed = false
    isTransitive = false
}
dependencies {
    add(jars.name, "com.github.luben:zstd-jni:1.5.7-23:$zstdClassifier")
    add(jars.name, "org.bytedeco:javacpp:1.5.13")
    add(jars.name, "org.bytedeco:ffmpeg:8.0.1-1.5.13")
    add(jars.name, files(ffmpegNativesJar))
    add(jars.name, project(":forgeguard"))
}

val gameRuntime = tasks.register<Sync>("gameRuntime") {
    group = "distribution"
    description = "Export the Minecraft libraries and Slint launcher manifest."
    val classifier = ffmpegClassifier
    val nativeName = ffmpegNativesJar.name
    val output = layout.buildDirectory.dir("game-runtime")
    inputs.property("mediaPlatform", classifier)
    inputs.property("mediaNative", nativeName)
    from(jars)
    into(output)
    duplicatesStrategy = DuplicatesStrategy.FAIL
    // Also remove stale jars from other platforms and previous schema versions.
    outputs.upToDateWhen { false }
    doLast {
        val dir = output.get().asFile
        val names = dir.listFiles().orEmpty().map { it.name }
        check(names.size == 5 && nativeName in names && "forgeguard.jar" in names) {
            "Unexpected game runtime files $names"
        }
        val manifest = linkedMapOf(
            "schema" to 2,
            "zstd" to listOf(names.single { it.startsWith("zstd-jni-") }),
            "media" to listOf(
                names.single { it.startsWith("javacpp-") },
                names.single { it.startsWith("ffmpeg-") && it != nativeName },
                nativeName,
            ),
            "mediaNative" to nativeName,
            "mediaPlatform" to classifier,
            "forgeguard" to "forgeguard.jar",
        )
        dir.resolve("manifest.json").writeText(JsonOutput.toJson(manifest) + "\n")
    }
}

tasks.assemble { dependsOn(gameRuntime) }

// Verify the same schema and classpath order consumed by the launcher.
tasks.check {
    dependsOn(gameRuntime)
    val output = layout.buildDirectory.dir("game-runtime")
    val expectedPlatform = ffmpegClassifier
    val expectedZstd = zstdClassifier
    doLast {
        val dir = output.get().asFile
        val manifest = groovy.json.JsonSlurper().parse(dir.resolve("manifest.json")) as Map<*, *>
        check(manifest["schema"] == 2 && "kotlin" !in manifest)
        check(manifest["mediaPlatform"] == expectedPlatform)
        val media = manifest["media"] as List<*>
        val zstd = (manifest["zstd"] as List<*>).single().toString()
        check(zstd.endsWith("-$expectedZstd.jar"))
        check(media.size == 3 && media[0].toString().startsWith("javacpp-"))
        check(media[1].toString().startsWith("ffmpeg-") && media[2] == manifest["mediaNative"])
        val expected = media + listOf(zstd, manifest["forgeguard"], "manifest.json")
        check(dir.list().orEmpty().toSet() == expected.toSet())
    }
}
