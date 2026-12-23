buildscript {
    // Keep AGP's built-in Kotlin and the Compose compiler on the same version.
    repositories { google(); mavenCentral() }
    dependencies {
        val kotlinVersion = "2.5.0"
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:$kotlinVersion")
        classpath("org.jetbrains.kotlin:compose-compiler-gradle-plugin:$kotlinVersion")
    }
}
plugins {
    id("com.android.application") version "9.5.3" apply false
}
