package io.github.iamwehi.kelpie

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import io.github.iamwehi.kelpie.ui.KelpieNavigation
import io.github.iamwehi.kelpie.ui.theme.KelpieTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val app = application as KelpieApplication
        setContent { KelpieTheme { KelpieNavigation(app.hosts, app.preferences) } }
    }
}
