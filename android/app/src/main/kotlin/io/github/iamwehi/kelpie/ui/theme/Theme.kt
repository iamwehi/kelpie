package io.github.iamwehi.kelpie.ui.theme

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.data.ThemeMode

/**
 * Colors Material's scheme has no slot for: the accent for the main action (the scheme's primary
 * under dynamic color), status tones and the terminal.
 */
@Immutable
data class KelpieColors(
    val accent: Color,
    val onAccent: Color,
    val good: Color,
    val active: Color,
    val warn: Color,
    val bad: Color,
    val muted: Color,
    val terminal: Color,
    val onTerminal: Color,
)

/** The launcher icon's amber: the mascot's disc and the terminal prompt, whatever the theme. */
val Amber = Color(0xFFF5B841)
private val AmberInk = Color(0xFF2A1D00)
private val TerminalBlack = Color(0xFF0F0D0B)
private val TerminalCream = Color(0xFFE8DFD2)

private val DarkKelpie = KelpieColors(
    accent = Amber,
    onAccent = AmberInk,
    good = Color(0xFF7FD49B),
    active = Color(0xFF74BDF2),
    warn = Amber,
    bad = Color(0xFFFF8370),
    muted = Color(0xFF8D8071),
    terminal = TerminalBlack,
    onTerminal = TerminalCream,
)

private val LightKelpie = KelpieColors(
    accent = Amber,
    onAccent = AmberInk,
    good = Color(0xFF2B7A4B),
    active = Color(0xFF2468A8),
    warn = Color(0xFFA36100),
    bad = Color(0xFFBF3421),
    muted = Color(0xFF8A7D6E),
    terminal = TerminalBlack,
    onTerminal = TerminalCream,
)

val LocalKelpieColors = staticCompositionLocalOf { DarkKelpie }

/** Without dynamic color (before Android 12): warm near-black with the launcher icon's amber and copper. */
private val DarkScheme = darkColorScheme(
    primary = Amber,
    onPrimary = AmberInk,
    primaryContainer = Color(0xFF4A3500),
    onPrimaryContainer = Color(0xFFFFDF9E),
    inversePrimary = Color(0xFF7A5200),
    secondary = Color(0xFFE0A27A),
    onSecondary = Color(0xFF3B1F0C),
    secondaryContainer = Color(0xFF4F3220),
    onSecondaryContainer = Color(0xFFFFDCC6),
    tertiary = Color(0xFF93D5B8),
    onTertiary = Color(0xFF003826),
    tertiaryContainer = Color(0xFF1D4B3A),
    onTertiaryContainer = Color(0xFFAFF1D3),
    error = Color(0xFFFFB4A8),
    onError = Color(0xFF561E15),
    errorContainer = Color(0xFF73342A),
    onErrorContainer = Color(0xFFFFDAD4),
    background = Color(0xFF151210),
    onBackground = Color(0xFFEFE4D6),
    surface = Color(0xFF151210),
    onSurface = Color(0xFFEFE4D6),
    surfaceVariant = Color(0xFF40382F),
    onSurfaceVariant = Color(0xFFC4B6A3),
    surfaceTint = Amber,
    inverseSurface = Color(0xFFEFE4D6),
    inverseOnSurface = Color(0xFF362F2A),
    outline = Color(0xFF8D8071),
    outlineVariant = Color(0xFF40382F),
    surfaceBright = Color(0xFF3C352F),
    surfaceDim = Color(0xFF151210),
    surfaceContainerLowest = Color(0xFF0F0D0B),
    surfaceContainerLow = Color(0xFF1B1714),
    surfaceContainer = Color(0xFF221D19),
    surfaceContainerHigh = Color(0xFF2C2621),
    surfaceContainerHighest = Color(0xFF37302A),
)

/** Cream paper with deep amber ink. */
private val LightScheme = lightColorScheme(
    primary = Color(0xFF7A5200),
    onPrimary = Color.White,
    primaryContainer = Color(0xFFFFDF9E),
    onPrimaryContainer = AmberInk,
    inversePrimary = Amber,
    secondary = Color(0xFF8A4F2A),
    onSecondary = Color.White,
    secondaryContainer = Color(0xFFF6DCC8),
    onSecondaryContainer = Color(0xFF331705),
    tertiary = Color(0xFF2F6B55),
    onTertiary = Color.White,
    tertiaryContainer = Color(0xFFBFE8D6),
    onTertiaryContainer = Color(0xFF06301F),
    error = Color(0xFFB3261E),
    onError = Color.White,
    errorContainer = Color(0xFFF9DEDC),
    onErrorContainer = Color(0xFF410E0B),
    background = Color(0xFFFBF5EA),
    onBackground = Color(0xFF241D1A),
    surface = Color(0xFFFBF5EA),
    onSurface = Color(0xFF241D1A),
    surfaceVariant = Color(0xFFECE1D0),
    onSurfaceVariant = Color(0xFF5C5145),
    surfaceTint = Color(0xFF7A5200),
    inverseSurface = Color(0xFF362F2A),
    inverseOnSurface = Color(0xFFFBEFE2),
    outline = Color(0xFF8C7F70),
    outlineVariant = Color(0xFFD8CBB8),
    surfaceBright = Color(0xFFFBF5EA),
    surfaceDim = Color(0xFFE0D5C3),
    surfaceContainerLowest = Color.White,
    surfaceContainerLow = Color(0xFFF7EFE2),
    surfaceContainer = Color(0xFFF2E9DA),
    surfaceContainerHigh = Color(0xFFECE2D1),
    surfaceContainerHighest = Color(0xFFE6DBC8),
)

private val KelpieShapes = Shapes(
    extraSmall = RoundedCornerShape(8.dp),
    small = RoundedCornerShape(12.dp),
    medium = RoundedCornerShape(16.dp),
    large = RoundedCornerShape(22.dp),
    extraLarge = RoundedCornerShape(30.dp),
)

private val Weights = listOf(
    FontWeight.Normal,
    FontWeight.Medium,
    FontWeight.SemiBold,
    FontWeight.Bold,
    FontWeight.ExtraBold,
    FontWeight.Black,
)

/** A variable font (bundled, SIL OFL; licenses in assets/licenses) at each of [Weights]. */
private fun variable(font: Int, vararg axes: FontVariation.Setting) = FontFamily(
    Weights.map { weight ->
        Font(font, weight, variationSettings = FontVariation.Settings(FontVariation.weight(weight.weight), *axes))
    },
)

/** Inter for text; its optical size axis draws large type tighter. */
private val Inter = variable(R.font.inter, FontVariation.Setting("opsz", 14f))
private val InterDisplay = variable(R.font.inter, FontVariation.Setting("opsz", 32f))

/** JetBrains Mono: terminals, code, and machine-flavored details. */
val Mono = variable(R.font.jetbrains_mono)

private fun TextStyle.inter(weight: FontWeight, spacing: Double, display: Boolean = false) = copy(
    fontFamily = if (display) InterDisplay else Inter,
    fontWeight = weight,
    letterSpacing = spacing.sp,
)

/** Material's type scale in Inter, tracked for Inter rather than Roboto. */
private val KelpieTypography = Typography().run {
    copy(
        displayLarge = displayLarge.inter(FontWeight.ExtraBold, -1.5, display = true),
        displayMedium = displayMedium.inter(FontWeight.ExtraBold, -1.0, display = true),
        displaySmall = displaySmall.inter(FontWeight.ExtraBold, -0.75, display = true),
        headlineLarge = headlineLarge.inter(FontWeight.ExtraBold, -0.75, display = true),
        headlineMedium = headlineMedium.inter(FontWeight.Bold, -0.5, display = true),
        headlineSmall = headlineSmall.inter(FontWeight.Bold, -0.4, display = true),
        titleLarge = titleLarge.inter(FontWeight.Bold, -0.3, display = true),
        titleMedium = titleMedium.inter(FontWeight.SemiBold, -0.1),
        titleSmall = titleSmall.inter(FontWeight.SemiBold, 0.0),
        bodyLarge = bodyLarge.inter(FontWeight.Normal, -0.1).copy(lineHeight = 24.sp),
        bodyMedium = bodyMedium.inter(FontWeight.Normal, 0.0).copy(lineHeight = 21.sp),
        bodySmall = bodySmall.inter(FontWeight.Normal, 0.1),
        labelLarge = labelLarge.inter(FontWeight.SemiBold, 0.0),
        labelMedium = labelMedium.inter(FontWeight.SemiBold, 0.2),
        labelSmall = labelSmall.inter(FontWeight.Medium, 0.3),
    )
}

/** Small monospace text for places, addresses and other machine-flavored details. */
val MetaStyle = TextStyle(fontFamily = Mono, fontSize = 12.sp, lineHeight = 16.sp, letterSpacing = 0.sp)

/**
 * Material 3 with the wallpaper's dynamic color on Android 12+, and Kelpie's own palette (the
 * launcher icon's amber on warm dark or cream) before that. Status tones are the same in both.
 */
@Composable
fun KelpieTheme(mode: ThemeMode = ThemeMode.SYSTEM, content: @Composable () -> Unit) {
    val context = LocalContext.current
    val dark = when (mode) {
        ThemeMode.SYSTEM -> isSystemInDarkTheme()
        ThemeMode.LIGHT -> false
        ThemeMode.DARK -> true
    }
    val dynamic = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
    val scheme = when {
        dynamic -> if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        dark -> DarkScheme
        else -> LightScheme
    }
    val kelpie = (if (dark) DarkKelpie else LightKelpie).let {
        if (dynamic) it.copy(accent = scheme.primary, onAccent = scheme.onPrimary) else it
    }
    CompositionLocalProvider(LocalKelpieColors provides kelpie) {
        MaterialTheme(
            colorScheme = scheme,
            shapes = KelpieShapes,
            typography = KelpieTypography,
            content = content,
        )
    }
}
