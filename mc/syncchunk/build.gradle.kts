plugins {
    kotlin("jvm") version "2.4.10"
}

repositories {
    mavenCentral()
}

dependencies {
    // The standalone backup tools supply their own Zstd runtime.
    implementation("com.google.code.gson:gson:2.10")
    implementation("com.github.luben:zstd-jni:1.5.7-11")
    testImplementation(kotlin("test"))
    testRuntimeOnly("org.junit.platform:junit-platform-launcher")
}

kotlin {
    jvmToolchain(25)
}

sourceSets.main {
    java.srcDirs("../common/codec/src/main/java", "../common/codec/src/dedicated/java")
}

tasks.test {
    useJUnitPlatform()
}
