import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val keystoreProps = Properties().apply {
    val file = rootProject.file("keystore.properties")
    if (file.exists()) {
        file.inputStream().use { load(it) }
    }
}

fun signingValue(envKey: String, propKey: String): String? =
    System.getenv(envKey)?.takeIf { it.isNotBlank() }
        ?: keystoreProps.getProperty(propKey)?.takeIf { it.isNotBlank() }

val releaseStoreFile = signingValue("MAILCRAFT_ANDROID_KEYSTORE", "storeFile")
val releaseStorePassword = signingValue("MAILCRAFT_ANDROID_KEYSTORE_PASSWORD", "storePassword")
val releaseKeyAlias = signingValue("MAILCRAFT_ANDROID_KEY_ALIAS", "keyAlias")
val releaseKeyPassword = signingValue("MAILCRAFT_ANDROID_KEY_PASSWORD", "keyPassword")
val hasReleaseSigning =
    releaseStoreFile != null &&
        releaseStorePassword != null &&
        releaseKeyAlias != null &&
        releaseKeyPassword != null

android {
    namespace = "io.github.billsecond.mailcraft"
    compileSdk = 35

    defaultConfig {
        applicationId = "io.github.billsecond.mailcraft"
        minSdk = 26
        targetSdk = 35
        versionCode = 300
        versionName = "0.3.0"

        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = file(releaseStoreFile!!)
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
        }
        release {
            isMinifyEnabled = false
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }
}

dependencies {
    implementation("androidx.games:games-activity:4.4.0")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
}

// Optional helper tasks to invoke cargo-ndk from Gradle when desired.
val workspaceRoot = rootProject.projectDir.parentFile.parentFile

tasks.register<Exec>("cargoNdkDebug") {
    workingDir = workspaceRoot
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "x86_64",
        "-o", "packaging/android/app/src/main/jniLibs",
        "build", "-p", "mailcraft-android",
    )
}

tasks.register<Exec>("cargoNdkRelease") {
    workingDir = workspaceRoot
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "x86_64",
        "-o", "packaging/android/app/src/main/jniLibs",
        "build", "-p", "mailcraft-android", "--release",
    )
}
