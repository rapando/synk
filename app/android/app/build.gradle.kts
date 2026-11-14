import java.util.Properties

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// Held-file wake-up (task 18): FCM is configured from google-services.json, which the
// owner downloads from the Firebase console (app/README.md "Push"). Without it the app
// builds and runs with push off: Firebase is never initialised, no token is sent, and
// held files are fetched when Synk next runs.
if (file("google-services.json").exists()) {
    apply(plugin = "com.google.gms.google-services")
}

// Release signing (security review L7; docs/RELEASING.md). The owner's keystore is
// described by app/android/key.properties (git-ignored): storeFile (relative to
// app/android or absolute), storePassword, keyAlias, keyPassword. Without it the
// release APK is signed with the debug key, which cannot update an APK built on
// another machine, so the build says so loudly.
val keyPropertiesFile = rootProject.file("key.properties")
val keyProperties: Properties? =
    if (keyPropertiesFile.exists()) {
        Properties().apply { keyPropertiesFile.inputStream().use { load(it) } }
    } else {
        null
    }

android {
    namespace = "dev.synk.synk"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "dev.synk.synk"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        // Uses the version code from pubspec.yaml. When using split APKs, 1000 * ABI_VERSION
        // is added automatically by Flutter. (https://developer.android.com/studio/build/configure-apk-splits#configure-APK-versions)
        // You can force using the value of versionCode by specifying the `-P force-version-code-ignoring-abi=true`
        // flag during build.
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    signingConfigs {
        if (keyProperties != null) {
            create("release") {
                fun prop(name: String): String =
                    keyProperties.getProperty(name)?.takeIf { it.isNotBlank() }
                        ?: throw GradleException("key.properties has no $name")
                storeFile = rootProject.file(prop("storeFile"))
                storePassword = prop("storePassword")
                keyAlias = prop("keyAlias")
                keyPassword = prop("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            signingConfig =
                if (keyProperties != null) {
                    signingConfigs.getByName("release")
                } else {
                    logger.warn(
                        "WARNING: app/android/key.properties not found; the release APK is " +
                            "DEBUG-SIGNED and cannot update an install signed with another key " +
                            "(docs/RELEASING.md).",
                    )
                    signingConfigs.getByName("debug")
                }
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}

dependencies {
    // NotificationCompat/ServiceCompat, FileProvider, IntentCompat (task 17).
    implementation("androidx.core:core:1.13.1")
    // registerForActivityResult (document picker, permission requests).
    implementation("androidx.activity:activity:1.8.1")
    // Held-file wake-up (task 18): FirebaseMessagingService. Inert without
    // google-services.json (no FirebaseApp is initialised).
    implementation(platform("com.google.firebase:firebase-bom:35.2.0"))
    implementation("com.google.firebase:firebase-messaging")
}
