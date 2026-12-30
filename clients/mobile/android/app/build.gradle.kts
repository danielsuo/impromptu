import java.io.File
import java.nio.file.Files
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFile
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction

plugins {
  id("com.android.application")
}

abstract class SyncZoneAAssetsTask : DefaultTask() {
  @get:Input
  abstract val sourceDirPath: Property<String>

  @get:OutputDirectory
  abstract val outputDir: DirectoryProperty

  init {
    // Source lives outside the Gradle project and is refreshed by clients/mobile/scripts/sync_web.sh.
    outputs.upToDateWhen { false }
  }

  @TaskAction
  fun sync() {
    val src = File(sourceDirPath.get())
    val index = File(src, "index.html")
    if (!src.isDirectory || !index.isFile || index.length() == 0L) {
      throw GradleException(
        "Zone A entry point '${index.path}' is missing or empty. " +
          "Run ./clients/mobile/scripts/build_android.sh --sync-only first."
      )
    }
    val outRoot = outputDir.get().asFile
    outRoot.deleteRecursively()
    val dstRoot = File(outRoot, "www")
    if (!dstRoot.mkdirs() && !dstRoot.isDirectory) {
      throw GradleException("Failed to create generated assets directory '${dstRoot.path}'.")
    }
    val srcPath = src.toPath().toAbsolutePath().normalize()
    val dstPath = dstRoot.toPath().toAbsolutePath().normalize()
    Files.walk(srcPath).use { stream ->
      stream.forEach { entry ->
        if (Files.isSymbolicLink(entry)) {
          throw GradleException("Refusing to bundle symbolic link inside Zone A assets: $entry")
        }
        val rel = srcPath.relativize(entry)
        if (rel.toString().isEmpty()) return@forEach
        val target = dstPath.resolve(rel).normalize()
        if (!target.startsWith(dstPath)) {
          throw GradleException("Zone A asset path escapes staging root: $entry")
        }
        if (Files.isDirectory(entry)) {
          Files.createDirectories(target)
        } else if (Files.isRegularFile(entry)) {
          Files.createDirectories(target.parent)
          Files.copy(entry, target)
        }
      }
    }
  }
}

abstract class RewriteShortcutsTargetPackageTask : DefaultTask() {
  @get:InputFile
  abstract val templateFile: RegularFileProperty

  @get:Input
  abstract val targetPackage: Property<String>

  @get:OutputDirectory
  abstract val outputDir: DirectoryProperty

  @TaskAction
  fun generate() {
    val xmlDir = File(outputDir.get().asFile, "xml")
    xmlDir.mkdirs()
    val source = templateFile.get().asFile.readText(Charsets.UTF_8)
    val rewritten = source.replace(
      "android:targetPackage=\"is.suo.impromptu\"",
      "android:targetPackage=\"${targetPackage.get()}\"",
    )
    File(xmlDir, "shortcuts.xml").writeText(rewritten, Charsets.UTF_8)
  }
}

val defaultApplicationId = "is.suo.impromptu"
val appIdRegex = Regex("^[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z][A-Za-z0-9_]*)+$")
val semverRegex = Regex("^(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)$")

val resolvedApplicationId: String = providers
  .gradleProperty("IMP_ANDROID_APPLICATION_ID")
  .orElse(providers.environmentVariable("IMP_ANDROID_APPLICATION_ID"))
  .orElse(defaultApplicationId)
  .get()
  .trim()
  .ifEmpty { defaultApplicationId }
if (!appIdRegex.matches(resolvedApplicationId)) {
  throw GradleException("IMP_ANDROID_APPLICATION_ID is malformed: '$resolvedApplicationId'")
}

val resolvedVersionName: String = providers
  .gradleProperty("VERSION_NAME")
  .orElse(providers.environmentVariable("VERSION_NAME"))
  .orNull
  ?.trim()
  ?: throw GradleException("VERSION_NAME must be set in gradle.properties or via -PVERSION_NAME.")
if (!semverRegex.matches(resolvedVersionName)) {
  throw GradleException("VERSION_NAME must be canonical X.Y.Z semver: '$resolvedVersionName'")
}

val resolvedVersionCodeRaw: String = providers
  .gradleProperty("VERSION_CODE")
  .orElse(providers.environmentVariable("VERSION_CODE"))
  .orElse("1")
  .get()
  .trim()
val resolvedVersionCode: Int = resolvedVersionCodeRaw.toIntOrNull()
  ?.takeIf { it in 1..2_100_000_000 }
  ?: throw GradleException("VERSION_CODE must be an integer in 1..2100000000: '$resolvedVersionCodeRaw'")

val keystorePath = providers.environmentVariable("ANDROID_KEYSTORE_PATH").orNull?.takeIf { it.isNotBlank() }
val keystorePassword = providers.environmentVariable("ANDROID_KEYSTORE_PASSWORD").orNull?.takeIf { it.isNotEmpty() }
val keyAliasEnv = providers.environmentVariable("ANDROID_KEY_ALIAS").orNull?.takeIf { it.isNotBlank() }
val keyPasswordEnv = providers.environmentVariable("ANDROID_KEY_PASSWORD").orNull?.takeIf { it.isNotEmpty() }
val signingFields = listOf(keystorePath, keystorePassword, keyAliasEnv, keyPasswordEnv)
val hasAnySigning = signingFields.any { it != null }
val hasFullSigning = signingFields.all { it != null }
if (hasAnySigning && !hasFullSigning) {
  throw GradleException(
    "Incomplete Android signing environment: set ANDROID_KEYSTORE_PATH, " +
      "ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, and ANDROID_KEY_PASSWORD together."
  )
}

val zoneAWwwDir: String = providers
  .environmentVariable("IMP_MOBILE_WWW_DIR")
  .orNull
  ?.takeIf { it.isNotBlank() }
  ?: rootProject.file("../www").absolutePath

android {
  namespace = "is.suo.impromptu"
  compileSdk = 36
  buildToolsVersion = "36.0.0"

  defaultConfig {
    applicationId = resolvedApplicationId
    minSdk = 29
    targetSdk = 36
    versionCode = resolvedVersionCode
    versionName = resolvedVersionName
  }

  signingConfigs {
    if (hasFullSigning) {
      create("release") {
        storeFile = file(requireNotNull(keystorePath))
        storePassword = requireNotNull(keystorePassword)
        keyAlias = requireNotNull(keyAliasEnv)
        keyPassword = requireNotNull(keyPasswordEnv)
      }
    }
  }

  buildTypes {
    release {
      isMinifyEnabled = true
      isShrinkResources = true
      // Impromptu Android host uses WebViewCompat.addWebMessageListener with no
      // reflection-based JavaScript bridge; default AndroidX consumer rules apply.
      proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
      if (hasFullSigning) {
        signingConfig = signingConfigs.getByName("release")
      }
    }
  }

  compileOptions {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
  }

  testOptions {
    unitTests {
      isReturnDefaultValues = false
    }
  }

  lint {
    abortOnError = true
    checkReleaseBuilds = true
  }
}

androidComponents {
  onVariants { variant ->
    val capName = variant.name.replaceFirstChar { it.uppercaseChar() }
    val syncTask = tasks.register("sync${capName}ZoneAAssets", SyncZoneAAssetsTask::class.java) {
      sourceDirPath.set(zoneAWwwDir)
    }
    variant.sources.assets?.addGeneratedSourceDirectory(syncTask, SyncZoneAAssetsTask::outputDir)

    if (resolvedApplicationId != defaultApplicationId) {
      val shortcutsTask = tasks.register(
        "generate${capName}ShortcutsRes",
        RewriteShortcutsTargetPackageTask::class.java,
      ) {
        templateFile.set(layout.projectDirectory.file("src/main/res/xml/shortcuts.xml"))
        targetPackage.set(resolvedApplicationId)
      }
      variant.sources.res?.addGeneratedSourceDirectory(
        shortcutsTask,
        RewriteShortcutsTargetPackageTask::outputDir,
      )
    }
  }
}

dependencies {
  implementation("androidx.core:core-ktx:1.17.0")
  implementation("androidx.activity:activity-ktx:1.12.4")
  implementation("androidx.webkit:webkit:1.15.0")

  testImplementation("junit:junit:4.13.2")
}
