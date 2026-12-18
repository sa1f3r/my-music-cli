plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.sa1f3r.music"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.sa1f3r.music"
        // getrandom() and friends used by the Rust engine need Android 9.
        minSdk = 28
        targetSdk = 35
        versionCode = 3
        versionName = "0.4.0-preview.3"
        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    packaging {
        // yt-dlp's Python and QuickJS run as programs, so they must be real files on disk.
        jniLibs {
            useLegacyPackaging = true
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Personal build: signed with the local debug key so it installs straight away.
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.media:media:1.7.0")
    // Python + yt-dlp + QuickJS for Android (the player runs yt-dlp itself, see YtDlp.kt).
    implementation("io.github.junkfood02.youtubedl-android:library:0.18.1")
}
