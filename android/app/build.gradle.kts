plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.pastelwave.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.pastelwave.app"
        minSdk = 26          // AudioFocusRequest / AudioTrack float 出力 / フォントXML
        targetSdk = 35
        versionCode = 6
        versionName = "2.3.0"
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            // 自分の署名設定に置き換えてください（今はデバッグ鍵で署名）
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

// ---- Rust コアのビルド（cargo-ndk）----------------------------------------
// 事前に: rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
//         cargo install cargo-ndk
// Rust を再ビルドしたくない時は ./gradlew assembleDebug -PskipRust
val rustDir = rootProject.projectDir.resolve("../rust")
val jniLibsDir = projectDir.resolve("src/main/jniLibs")

val cargoNdkBuild by tasks.registering(Exec::class) {
    group = "rust"
    description = "Rust コアを .so にビルドして jniLibs に配置"
    workingDir = rustDir
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a", "-t", "armeabi-v7a", "-t", "x86_64",
        "--platform", "26",
        "-o", jniLibsDir.absolutePath,
        "build", "--release", "--lib",
    )
    inputs.dir(rustDir.resolve("src"))
    inputs.file(rustDir.resolve("Cargo.toml"))
    outputs.dir(jniLibsDir)
}

tasks.named("preBuild") {
    if (!project.hasProperty("skipRust")) dependsOn(cargoNdkBuild)
}

dependencies {
    // AndroidX 不使用（MediaSession・通知・AudioTrack はすべて標準 API）
}
