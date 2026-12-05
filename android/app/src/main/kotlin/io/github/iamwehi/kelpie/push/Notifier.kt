package io.github.iamwehi.kelpie.push

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ProcessLifecycleOwner
import io.github.iamwehi.kelpie.MainActivity
import io.github.iamwehi.kelpie.R
import io.github.iamwehi.kelpie.core.AgentRecord
import io.github.iamwehi.kelpie.core.AgentState
import io.github.iamwehi.kelpie.core.PushNoticeRecord

/** Shows the hosts' push notices as Android notifications, one per agent. */
class Notifier(private val context: Context) {
    private val manager = NotificationManagerCompat.from(context)

    fun show(notice: PushNoticeRecord) {
        when (notice) {
            is PushNoticeRecord.Agent -> showAgent(notice.agent, notice.excerpt)
            is PushNoticeRecord.Clear -> cancel(notice.hostId, notice.paneId)
            is PushNoticeRecord.Test -> post(
                "test/${notice.hostId}",
                NotificationCompat.Builder(context, CHANNEL_BLOCKED)
                    .setContentTitle(context.getString(R.string.notify_test_title))
                    .setContentText(context.getString(R.string.notify_test_text, notice.hostLabel))
                    .setContentIntent(openApp(null, null)),
            )
        }
    }

    private fun showAgent(agent: AgentRecord, excerpt: String?) {
        // Already on screen: the agent's own view says it all.
        if (viewing == agent.hostId to agent.paneId &&
            ProcessLifecycleOwner.get().lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        ) {
            return
        }
        val name = agent.paneName ?: agent.agent ?: context.getString(R.string.notify_agent)
        val (channel, title) = when (agent.status) {
            AgentState.BLOCKED -> CHANNEL_BLOCKED to context.getString(R.string.notify_blocked, name)
            AgentState.ERROR -> CHANNEL_ERROR to context.getString(R.string.notify_error, name)
            AgentState.DONE -> CHANNEL_DONE to context.getString(R.string.notify_done, name)
            else -> return
        }
        val place = context.getString(R.string.notify_place, agent.workspace, agent.tab)
        val builder = NotificationCompat.Builder(context, channel)
            .setContentTitle(title)
            .setContentText(excerpt?.lineSequence()?.lastOrNull { it.isNotBlank() }?.trim() ?: place)
            .setSubText(agent.hostLabel)
            .setWhen(agent.statusSinceMs.toLong())
            .setShowWhen(true)
            .setContentIntent(openApp(agent.hostId, agent.paneId))
            .setCategory(if (agent.status == AgentState.ERROR) NotificationCompat.CATEGORY_ERROR else NotificationCompat.CATEGORY_STATUS)
        if (excerpt != null) builder.setStyle(NotificationCompat.BigTextStyle().bigText(excerpt).setSummaryText(place))
        post(tag(agent.hostId, agent.paneId), builder)
    }

    fun cancel(hostId: String, paneId: String) = manager.cancel(tag(hostId, paneId), ID)

    private fun post(tag: String, builder: NotificationCompat.Builder) {
        val allowed = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        if (!allowed) return
        builder.setSmallIcon(R.drawable.ic_notification).setAutoCancel(true).setOnlyAlertOnce(false)
        manager.notify(tag, ID, builder.build())
    }

    /** Opens the app on the agent (or just the app). */
    private fun openApp(hostId: String?, paneId: String?): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
            .setAction(ACTION_OPEN_AGENT)
            .putExtra(EXTRA_HOST, hostId)
            .putExtra(EXTRA_PANE, paneId)
        val requestCode = "$hostId/$paneId".hashCode()
        return PendingIntent.getActivity(context, requestCode, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    companion object {
        const val ACTION_OPEN_AGENT = "io.github.iamwehi.kelpie.OPEN_AGENT"
        const val EXTRA_HOST = "io.github.iamwehi.kelpie.HOST_ID"
        const val EXTRA_PANE = "io.github.iamwehi.kelpie.PANE_ID"
        private const val CHANNEL_BLOCKED = "agents_blocked"
        private const val CHANNEL_ERROR = "agents_error"
        private const val CHANNEL_DONE = "agents_done"
        private const val ID = 1

        /** The agent whose screen is open (host id, pane id), if any. */
        @Volatile
        var viewing: Pair<String, String>? = null

        private fun tag(hostId: String, paneId: String) = "agent/$hostId/$paneId"

        /** Creates the notification channels (idempotent). */
        fun createChannels(context: Context) {
            val manager = context.getSystemService(NotificationManager::class.java)
            manager.createNotificationChannels(
                listOf(
                    NotificationChannel(CHANNEL_BLOCKED, context.getString(R.string.channel_blocked), NotificationManager.IMPORTANCE_HIGH)
                        .apply { description = context.getString(R.string.channel_blocked_text) },
                    NotificationChannel(CHANNEL_ERROR, context.getString(R.string.channel_error), NotificationManager.IMPORTANCE_HIGH)
                        .apply { description = context.getString(R.string.channel_error_text) },
                    NotificationChannel(CHANNEL_DONE, context.getString(R.string.channel_done), NotificationManager.IMPORTANCE_DEFAULT)
                        .apply { description = context.getString(R.string.channel_done_text) },
                ),
            )
        }
    }
}
