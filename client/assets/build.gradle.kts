plugins {
    `java-library`
}

// Keep the classpath used by the mediaproc audio tests.
tasks.processResources {
    from("../launcher/assets") {
        include("empty.ogg")
        into("assets")
    }
}

base {
    archivesName.set("rdi-assets")
}
