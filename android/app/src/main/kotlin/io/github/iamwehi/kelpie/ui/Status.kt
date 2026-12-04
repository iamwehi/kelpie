package io.github.iamwehi.kelpie.ui

import android.text.format.DateUtils
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.ui.theme.LocalKelpieColors

/** How something is doing, shared by agents and host connections: picks the color and the glyph. */
enum class Tone { GOOD, ACTIVE, WARN, BAD, MUTED }

fun AgentState.tone(): Tone = when (this) {
    AgentState.BLOCKED -> Tone.WARN
    AgentState.ERROR -> Tone.BAD
    AgentState.DONE -> Tone.GOOD
    AgentState.WORKING -> Tone.ACTIVE
    AgentState.IDLE, AgentState.UNKNOWN -> Tone.MUTED
}

@Composable
fun Tone.color(): Color {
    val colors = LocalKelpieColors.current
    return when (this) {
        Tone.GOOD -> colors.good
        Tone.ACTIVE -> colors.active
        Tone.WARN -> colors.warn
        Tone.BAD -> colors.bad
        Tone.MUTED -> colors.muted
    }
}

/**
 * A status glyph: a check (good), a turning arc (active), a pulsing dot (warn), a cross (bad) or a
 * hollow ring (muted).
 */
@Composable
fun StatusIndicator(tone: Tone, modifier: Modifier = Modifier, size: Dp = 22.dp) {
    val color = tone.color()
    val ink = MaterialTheme.colorScheme.surface
    val phase: State<Float>? = when (tone) {
        Tone.ACTIVE -> rememberInfiniteTransition(label = "active").animateFloat(
            initialValue = 0f,
            targetValue = 1f,
            animationSpec = infiniteRepeatable(tween(1_100, easing = LinearEasing)),
            label = "turn",
        )
        Tone.WARN -> rememberInfiniteTransition(label = "warn").animateFloat(
            initialValue = 0f,
            targetValue = 1f,
            animationSpec = infiniteRepeatable(tween(1_500), RepeatMode.Restart),
            label = "pulse",
        )
        else -> null
    }
    Canvas(modifier.size(size)) {
        val r = this.size.minDimension / 2
        when (tone) {
            Tone.GOOD -> {
                drawCircle(color, r * 0.82f)
                glyph(ink, r, listOf(-0.36f to 0.02f, -0.1f to 0.28f, 0.38f to -0.24f))
            }
            Tone.BAD -> {
                drawCircle(color, r * 0.82f)
                glyph(ink, r, listOf(-0.27f to -0.27f, 0.27f to 0.27f))
                glyph(ink, r, listOf(0.27f to -0.27f, -0.27f to 0.27f))
            }
            Tone.ACTIVE -> {
                val stroke = r * 0.24f
                val inset = stroke / 2 + r * 0.1f
                drawCircle(color.copy(alpha = 0.22f), r - inset, style = Stroke(stroke))
                drawArc(
                    color,
                    startAngle = 360f * (phase?.value ?: 0f) - 90f,
                    sweepAngle = 110f,
                    useCenter = false,
                    topLeft = Offset(inset, inset),
                    size = Size(this.size.width - 2 * inset, this.size.height - 2 * inset),
                    style = Stroke(stroke, cap = StrokeCap.Round),
                )
            }
            Tone.WARN -> {
                val t = phase?.value ?: 0f
                drawCircle(color.copy(alpha = 0.5f * (1 - t)), r * (0.5f + 0.5f * t))
                drawCircle(color, r * 0.5f)
            }
            Tone.MUTED -> drawCircle(color, r * 0.6f, style = Stroke(r * 0.22f))
        }
    }
}

/** A stroked polyline through [points], given as fractions of [r] from the center. */
private fun DrawScope.glyph(color: Color, r: Float, points: List<Pair<Float, Float>>) {
    points.zipWithNext { (x1, y1), (x2, y2) ->
        drawLine(
            color,
            Offset(center.x + x1 * r, center.y + y1 * r),
            Offset(center.x + x2 * r, center.y + y2 * r),
            strokeWidth = r * 0.2f,
            cap = StrokeCap.Round,
        )
    }
}

/** A small colored label for an agent status. */
@Composable
fun StatusChip(state: AgentState, modifier: Modifier = Modifier) {
    val color = state.tone().color()
    Row(
        modifier.background(color.copy(alpha = 0.16f), CircleShape).padding(start = 8.dp, end = 10.dp, top = 5.dp, bottom = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(Modifier.size(8.dp).background(color, CircleShape))
        Text(
            stringResource(statusLabel(state)),
            style = MaterialTheme.typography.labelMedium,
            fontWeight = FontWeight.SemiBold,
            color = color,
        )
    }
}

fun statusLabel(state: AgentState): Int = when (state) {
    AgentState.BLOCKED -> R.string.status_blocked
    AgentState.ERROR -> R.string.status_error
    AgentState.DONE -> R.string.status_done
    AgentState.WORKING -> R.string.status_working
    AgentState.IDLE -> R.string.status_idle
    AgentState.UNKNOWN -> R.string.status_unknown
}

/** "codex", or the pane name when it has one. */
fun AgentRecord.title(): String = paneName ?: agent ?: paneId

/** "3 min. ago" style time since the status began. */
fun since(ms: ULong, now: Long = System.currentTimeMillis()): String =
    DateUtils.getRelativeTimeSpanString(ms.toLong(), now, DateUtils.MINUTE_IN_MILLIS).toString()

/** Used for text that should not follow the theme (e.g. QR codes). */
val QrDark = Color.Black
val QrLight = Color.White
