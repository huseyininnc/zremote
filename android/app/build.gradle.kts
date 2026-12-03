plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "com.zeynsoft.zremote"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.zeynsoft.zremote"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        // The Rust library is built for arm64 only (CMF Phone 1 and every current phone).
        ndk { abiFilters += "arm64-v8a" }
    }

    sourceSets["main"].java.srcDir("src/generated/kotlin")

    // Personal signing key; the keystore and its password live in ~/.gradle/gradle.properties,
    // never in the repository. Without them the release build is left unsigned.
    val storeFile = providers.gradleProperty("ZREMOTE_STORE_FILE").orNull
    val signing = storeFile?.let {
        signingConfigs.create("personal") {
            this.storeFile = file(it)
            storePassword = providers.gradleProperty("ZREMOTE_STORE_PASSWORD").get()
            keyAlias = providers.gradleProperty("ZREMOTE_KEY_ALIAS").get()
            keyPassword = storePassword
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signing
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        compose = true
    }
}

// Builds libzremote_mobile.so and its Kotlin bindings from crates/mobile before every build.
val buildRustLib by tasks.registering(Exec::class) {
    workingDir = rootProject.projectDir.parentFile
    commandLine("scripts/build-android-lib.sh", "release")
}
tasks.named("preBuild") { dependsOn(buildRustLib) }

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation("androidx.core:core-ktx:1.13.1")

    // uniffi's Kotlin bindings call the Rust library through JNA.
    implementation("net.java.dev.jna:jna:5.15.0@aar")
    // Play services draws the scanner UI, so the app needs no camera permission.
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")

    debugImplementation("androidx.compose.ui:ui-tooling")
}
