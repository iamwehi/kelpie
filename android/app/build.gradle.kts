import com.mikepenz.aboutlibraries.plugin.StrictMode
import org.gradle.api.artifacts.result.ResolvedComponentResult
import org.gradle.api.artifacts.result.ResolvedDependencyResult
import org.gradle.process.ExecOperations
import java.util.Properties
import javax.inject.Inject

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.kotlin.serialization)
    alias(libs.plugins.aboutlibraries.android)
}

val rustWorkspace: File = rootDir.parentFile

/**
 * Zig 0.17.x, which builds libghostty-vt for kelpie-core's `vt` feature: `$ZIG`, else `zig.path` in
 * local.properties, else `zig` on PATH. The sources come from scripts/fetch-libghostty-vt.sh.
 */
val zigPath: String = System.getenv("ZIG")
    ?: rootDir.resolve("local.properties").takeIf { it.isFile }?.let { file ->
        Properties().apply { file.inputStream().use { load(it) } }.getProperty("zig.path")
    }
    ?: "zig"
val androidAbis = listOf("arm64-v8a", "x86_64")
val minSdkLevel = 29

/** Set by the release workflow from the git tag; the defaults keep local builds working. */
val kelpieVersionName: String = providers.gradleProperty("kelpieVersionName").orNull ?: "0.1.0"
val kelpieVersionCode: Int = providers.gradleProperty("kelpieVersionCode").orNull?.toIntOrNull() ?: 1

/**
 * Release signing: set when `KELPIE_KEYSTORE_FILE` and its companions are in the environment
 * (the release workflow does this from repository secrets). Without them release builds are
 * unsigned, as before.
 */
val releaseKeystore: File? = System.getenv("KELPIE_KEYSTORE_FILE")?.let(::file)
val releaseKeystorePassword: String? = System.getenv("KELPIE_KEYSTORE_PASSWORD")
val releaseKeyAlias: String? = System.getenv("KELPIE_KEY_ALIAS")
val releaseKeyPassword: String? = System.getenv("KELPIE_KEY_PASSWORD")
if (releaseKeystore != null) {
    require(releaseKeystore.isFile) { "KELPIE_KEYSTORE_FILE is not a file: $releaseKeystore" }
    require(releaseKeystorePassword != null) { "KELPIE_KEYSTORE_PASSWORD is not set" }
    require(releaseKeyAlias != null) { "KELPIE_KEY_ALIAS is not set" }
    require(releaseKeyPassword != null) { "KELPIE_KEY_PASSWORD is not set" }
}

android {
    namespace = "io.github.iamwehi.kelpie"
    compileSdk = 37
    compileSdkMinor = 2 // Compose 1.13 requires 37.1+
    ndkVersion = "30.0.16248370"
    buildToolsVersion = "37.0.0"

    defaultConfig {
        applicationId = "io.github.iamwehi.kelpie"
        minSdk = minSdkLevel
        targetSdk = 37
        versionCode = kelpieVersionCode
        versionName = kelpieVersionName
        ndk { abiFilters += androidAbis }
    }

    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = releaseKeystore
                storePassword = releaseKeystorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfigs.findByName("release")?.let { signingConfig = it }
        }
    }

    buildFeatures { compose = true }

    // Reproducible builds (F-Droid): no dependency metadata blob signed by Google.
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
}

kotlin {
    jvmToolchain(21)
}

aboutLibraries {
    offlineMode = true
    license {
        strictMode = StrictMode.FAIL
        // OSI-approved licenses only (build prompt §2). Keep in sync with deny.toml.
        allowedLicenses.addAll(
            "Apache-2.0", "MIT", "BSD-2-Clause", "BSD-3-Clause", "ISC", "MPL-2.0", "Zlib", "Unicode-3.0",
        )
        // JNA is dual-licensed (LGPL-2.1-or-later OR Apache-2.0, see its POM); we use it under Apache-2.0.
        allowedLicensesMap = mapOf("LGPL-2.1-or-later" to listOf("net.java.dev.jna"))
    }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.compose.ui.tooling.preview)
    implementation(libs.activity.compose)
    implementation(libs.compose.material3.navigation.suite)
    implementation(libs.compose.material.icons.core)
    implementation(libs.lifecycle.runtime.compose)
    implementation(libs.lifecycle.viewmodel.compose)
    implementation(libs.lifecycle.viewmodel.navigation3)
    implementation(libs.lifecycle.process)
    implementation(libs.navigation3.runtime)
    implementation(libs.navigation3.ui)
    implementation(libs.adaptive.navigation3)
    implementation(libs.core.ktx)
    implementation(libs.datastore.preferences)
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.compose)
    implementation(libs.zxing.cpp)
    implementation(libs.kotlinx.serialization.json)
    implementation(libs.coroutines.android)
    implementation(libs.unifiedpush.connector)
    implementation("${libs.jna.get()}@aar")
    debugImplementation(libs.compose.ui.tooling)

    testImplementation(libs.junit)
    testImplementation(libs.coroutines.test)
}

/** Builds `kelpie-core` for every ABI with cargo-ndk into a jniLibs-shaped directory. */
abstract class CargoNdkTask : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations
    @get:InputFiles @get:PathSensitive(PathSensitivity.RELATIVE) abstract val sources: ConfigurableFileCollection
    @get:Internal abstract val workspace: DirectoryProperty
    @get:Internal abstract val ndkDirectory: DirectoryProperty
    @get:Input abstract val abis: ListProperty<String>
    @get:Input abstract val apiLevel: Property<Int>
    @get:Input abstract val release: Property<Boolean>
    @get:Input abstract val zig: Property<String>
    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun build() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        exec.exec {
            workingDir = workspace.get().asFile
            environment("ANDROID_NDK_HOME", ndkDirectory.get().asFile.absolutePath)
            environment("ZIG", zig.get())
            commandLine(
                buildList {
                    addAll(listOf("cargo", "ndk", "--platform", apiLevel.get().toString(), "-o", out.absolutePath))
                    abis.get().forEach { addAll(listOf("-t", it)) }
                    // `vt`: the terminal emulator (libghostty-vt).
                    addAll(listOf("build", "--locked", "-p", "kelpie-core", "--features", "vt"))
                    if (release.get()) add("--release")
                },
            )
        }
    }
}

/**
 * Generates Kotlin bindings from the built library (UniFFI library mode). The crate's own
 * `uniffi.toml` is picked up automatically; it is declared as an input only for up-to-date checks.
 */
abstract class UniffiBindgenTask : DefaultTask() {
    @get:Inject abstract val exec: ExecOperations
    @get:InputDirectory @get:PathSensitive(PathSensitivity.RELATIVE) abstract val jniLibs: DirectoryProperty
    @get:InputFile @get:PathSensitive(PathSensitivity.RELATIVE) abstract val config: RegularFileProperty
    @get:Internal abstract val workspace: DirectoryProperty
    @get:OutputDirectory abstract val outputDir: DirectoryProperty

    @TaskAction
    fun generate() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        // The metadata is architecture-independent, so any one ABI's library will do.
        val library = jniLibs.get().asFile.resolve("arm64-v8a/libkelpie_core.so")
        exec.exec {
            workingDir = workspace.get().asFile
            commandLine(
                "cargo", "run", "--locked", "-q", "-p", "uniffi-bindgen", "--",
                "generate", library.absolutePath,
                "--language", "kotlin",
                "--no-format",
                "--out-dir", out.absolutePath,
            )
        }
    }
}

val rustSources = files(
    rustWorkspace.resolve("Cargo.toml"),
    rustWorkspace.resolve("Cargo.lock"),
    rustWorkspace.resolve("rust-toolchain.toml"),
    fileTree(rustWorkspace.resolve("crates")) { exclude("**/target/**") },
    fileTree(rustWorkspace.resolve("tools")) { exclude("**/target/**") },
    rustWorkspace.resolve("third_party/libghostty-vt/libghostty-vt-1.0.2/LIB_VERSION"),
)

androidComponents {
    val ndkDir = sdkComponents.ndkDirectory
    onVariants { variant ->
        val name = variant.name.replaceFirstChar(Char::uppercase)
        val cargo = tasks.register<CargoNdkTask>("cargoNdk$name") {
            sources.from(rustSources)
            workspace = layout.projectDirectory.dir(rustWorkspace.absolutePath)
            ndkDirectory = ndkDir
            abis = androidAbis
            apiLevel = minSdkLevel
            release = variant.buildType == "release"
            zig = zigPath
            outputDir = layout.buildDirectory.dir("rust/${variant.name}/jniLibs")
        }
        val bindgen = tasks.register<UniffiBindgenTask>("uniffiBindgen$name") {
            jniLibs = cargo.flatMap { it.outputDir }
            config = layout.projectDirectory.file("${rustWorkspace.absolutePath}/crates/kelpie-core/uniffi.toml")
            workspace = layout.projectDirectory.dir(rustWorkspace.absolutePath)
            outputDir = layout.buildDirectory.dir("generated/uniffi/${variant.name}")
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargo, CargoNdkTask::outputDir)
        variant.sources.kotlin?.addGeneratedSourceDirectory(bindgen, UniffiBindgenTask::outputDir)
    }
}

/** Fails if any resolved component belongs to a banned group or is a banned module. */
abstract class BannedDependencyCheck : DefaultTask() {
    @get:Input abstract val resolved: ListProperty<String>
    @get:Input abstract val bannedGroups: ListProperty<String>
    @get:Input abstract val bannedModules: ListProperty<String>
    @get:OutputFile abstract val report: RegularFileProperty

    @TaskAction
    fun check() {
        val hits = resolved.get().filter { coordinate ->
            val group = coordinate.substringBefore(':')
            val module = coordinate.substringBeforeLast(':')
            bannedGroups.get().any { group == it || group.startsWith("$it.") } || module in bannedModules.get()
        }
        if (hits.isNotEmpty()) {
            throw GradleException("Banned (proprietary) dependencies found:\n" + hits.joinToString("\n") { "  $it" })
        }
        report.get().asFile.writeText(resolved.get().joinToString("\n", postfix = "\n"))
    }
}

fun collectComponents(root: ResolvedComponentResult): List<String> {
    val seen = linkedSetOf<String>()
    val queue = ArrayDeque(listOf(root))
    while (queue.isNotEmpty()) {
        val component = queue.removeFirst()
        val id = component.moduleVersion?.let { "${it.group}:${it.name}:${it.version}" } ?: continue
        if (!seen.add(id)) continue
        component.dependencies.filterIsInstance<ResolvedDependencyResult>().forEach { queue.add(it.selected) }
    }
    return seen.drop(1).sorted() // drop the project itself
}

val checkBannedDependencies = tasks.register<BannedDependencyCheck>("checkBannedDependencies") {
    val classpaths = listOf(
        "debugRuntimeClasspath", "releaseRuntimeClasspath",
        "debugUnitTestRuntimeClasspath", "debugAndroidTestRuntimeClasspath",
    )
    resolved = classpaths
        .map { name -> configurations.named(name).flatMap { it.incoming.resolutionResult.rootComponent } }
        .map { root -> root.map(::collectComponents) }
        .reduce { acc, next -> acc.zip(next) { a, b -> (a + b).distinct().sorted() } }
    bannedGroups = listOf("com.google.android.gms", "com.google.firebase", "com.google.mlkit", "com.google.android.datatransport")
    bannedModules = listOf("org.unifiedpush.android:embedded-fcm-distributor", "org.unifiedpush.android:foss-embedded-fcm-distributor")
    report = layout.buildDirectory.file("reports/dependencies/resolved.txt")
}

tasks.named("check") { dependsOn(checkBannedDependencies) }
