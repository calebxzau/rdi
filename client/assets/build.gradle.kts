plugins {
    `java-library`
}

// Preserve the classpath names used by mc-install, pack-proc and mediaproc tests.
tasks.processResources {
    from("../launcher/assets") {
        include("launcher_profiles.json", "forge-install-bootstrapper.jar", "overrides/**")
    }
    from("../launcher/assets") {
        include("empty.mp3", "empty.ogg")
        into("assets")
    }
}

base {
    archivesName.set("rdi-assets")
}
