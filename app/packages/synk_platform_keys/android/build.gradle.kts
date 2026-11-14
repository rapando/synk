// Synk platform keys: Android Keystore device key, AES-GCM wrapping key, BiometricPrompt.
// Plugin and Kotlin versions come from the app's settings.gradle.kts.
group = "dev.synk.platform_keys"
version = "1.0"

plugins {
    id("com.android.library")
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

android {
    namespace = "dev.synk.platform_keys"
    compileSdk = 36

    defaultConfig {
        minSdk = 24
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // Latest stable (androidx.biometric releases page, checked 2026-11-14).
    implementation("androidx.biometric:biometric:1.1.0")
}
