import java.awt.Image
import java.awt.image.BufferedImage
import javax.imageio.ImageIO

plugins {
    id("com.android.application") version "9.5.3"
}

android {
    namespace = "io.github.billsecond.mailcraft"
    compileSdk = 37
    buildToolsVersion = "37.0.0"
    ndkVersion = "27.3.13750724"

    defaultConfig {
        applicationId = "io.github.billsecond.mailcraft"
        minSdk = 26
        targetSdk = 37
        versionCode = 1
        versionName = "0.3.0"
        ndk.abiFilters += setOf("arm64-v8a", "x86_64")
    }

    // No release key in the repository and no fallback to the debug key.
    val keyStorePath = providers.environmentVariable("MAILCRAFT_ANDROID_KEYSTORE").orNull
    val keyStorePassword = providers.environmentVariable("MAILCRAFT_ANDROID_KEYSTORE_PASSWORD").orNull
    val signingAlias = providers.environmentVariable("MAILCRAFT_ANDROID_KEY_ALIAS").orNull
    val signingPassword = providers.environmentVariable("MAILCRAFT_ANDROID_KEY_PASSWORD").orNull
    val signing = listOf(keyStorePath, keyStorePassword, signingAlias, signingPassword)
    if (signing.any { it != null }) {
        require(signing.none { it.isNullOrBlank() }) {
            "Incomplete Android release signing configuration. See packaging/android/README.md."
        }
        val releaseSigning = signingConfigs.create("release") {
            storeFile = file(requireNotNull(keyStorePath))
            storePassword = keyStorePassword
            keyAlias = signingAlias
            keyPassword = signingPassword
        }
        buildTypes.getByName("release").signingConfig = releaseSigning
    }
}

// Keep the original artwork in one place. Gradle owns the generated PNGs.
abstract class GenerateLauncherIcons : DefaultTask() {
    @get:InputFile
    @get:PathSensitive(PathSensitivity.NONE)
    abstract val artwork: RegularFileProperty

    @get:OutputDirectory
    abstract val resources: DirectoryProperty

    @TaskAction
    fun generate() {
        val source = ImageIO.read(artwork.get().asFile)
        val sizes = mapOf("mdpi" to 48, "hdpi" to 72, "xhdpi" to 96, "xxhdpi" to 144, "xxxhdpi" to 192)
        for ((density, size) in sizes) {
            val icon = BufferedImage(size, size, BufferedImage.TYPE_INT_ARGB)
            val canvas = icon.createGraphics()
            try {
                val scaled = source.getScaledInstance(size, size, Image.SCALE_AREA_AVERAGING)
                canvas.drawImage(scaled, 0, 0, null)
            } finally {
                canvas.dispose()
            }
            val output = resources.file("mipmap-$density/ic_launcher.png").get().asFile
            output.parentFile.mkdirs()
            ImageIO.write(icon, "png", output)
        }
    }
}

androidComponents.onVariants { variant ->
    val name = variant.name.replaceFirstChar { it.uppercase() }
    val launcherIcons = tasks.register<GenerateLauncherIcons>("generate${name}LauncherIcons") {
        artwork.set(rootProject.layout.projectDirectory.file("../../assets/app-icon/mailcraft-1024.png"))
    }
    variant.sources.res?.addGeneratedSourceDirectory(launcherIcons, GenerateLauncherIcons::resources)
}
