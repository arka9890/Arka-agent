package com.arka.agent.ui.screens

import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.arka.agent.ui.theme.Space
import com.arka.agent.ui.theme.clay
import com.arka.agent.ui.tr

/** Situs default: Rustudio Web (butuh WebGL2/WebGPU di browser). */
private const val WEBGL_DEFAULT_URL = "https://web.rustudio.org/"

/** Probe WebGL: kembalikan versi + renderer, atau laporkan tidak tersedia. */
private const val WEBGL_PROBE_JS =
    """(function(){try{var c=document.createElement('canvas');""" +
        """var gl=c.getContext('webgl2')||c.getContext('webgl')||c.getContext('experimental-webgl');""" +
        """if(!gl)return 'WebGL: TIDAK TERSEDIA di WebView ini';""" +
        """var ext=gl.getExtension('WEBGL_debug_renderer_info');""" +
        """var r=ext?gl.getParameter(ext.UNMASKED_RENDERER_WEBGL):gl.getParameter(gl.RENDERER);""" +
        """return 'WebGL OK | '+gl.getParameter(gl.VERSION)+' | '+r;}catch(e){return 'WebGL error: '+e.message;}})()"""

/** Halaman tes lokal: memastikan WebGL benar-benar menggambar, bukan cuma ada. */
private const val WEBGL_TEST_HTML =
    """<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1">""" +
        """<style>body{margin:0;background:#0e1015;color:#edeff5;font-family:sans-serif}canvas{display:block}</style></head>""" +
        """<body><canvas id="c" width="640" height="360"></canvas><p id="i" style="padding:12px">Memeriksa WebGL…</p>""" +
        """<script>var c=document.getElementById('c'),x=c.getContext('webgl2')||c.getContext('webgl');""" +
        """if(!x){document.getElementById('i').textContent='WebGL TIDAK TERSEDIA';}else{""" +
        """var ext=x.getExtension('WEBGL_debug_renderer_info');""" +
        """var r=ext?x.getParameter(ext.UNMASKED_RENDERER_WEBGL):x.getParameter(x.RENDERER);""" +
        """document.getElementById('i').textContent='WebGL OK | '+x.getParameter(x.VERSION)+' | '+r;""" +
        """x.viewport(0,0,c.width,c.height);x.clearColor(0.05,0.3,0.8,1);x.clear(x.COLOR_BUFFER_BIT);}</script></body></html>"""

private fun normalizeUrl(raw: String): String? {
    val t = raw.trim()
    if (t.isEmpty()) return null
    return if (t.startsWith("http://") || t.startsWith("https://")) t else "https://$t"
}

/**
 * WebGL native di dalam aplikasi lewat WebView (Chromium Android).
 *
 * Berbeda dengan tab Desktop/VNC: halaman dibuka langsung oleh aplikasi dan
 * memakai GPU perangkat lewat WebView, bukan Mesa di dalam proot — jadi
 * WebGL/WebGL2 yang butuh GPU langsung jalan tanpa VirGL/VNC.
 */
@Suppress("DEPRECATION")
@Composable
fun WebGlScreen(onClose: () -> Unit) {
    val urlState = remember { mutableStateOf(WEBGL_DEFAULT_URL) }
    val glState = remember { mutableStateOf("WebGL: memeriksa…") }
    val webState = remember { mutableStateOf<WebView?>(null) }
    var url by urlState
    var glStatus by glState

    fun loadTyped() {
        normalizeUrl(url)?.let { webState.value?.loadUrl(it) }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(clay.background)
            .padding(horizontal = Space.sm, vertical = Space.sm),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedButton(onClick = {
                val w = webState.value
                if (w != null && w.canGoBack()) w.goBack() else onClose()
            }) { Text("←") }
            Spacer(Modifier.width(Space.xs))
            OutlinedTextField(
                value = url,
                onValueChange = { url = it },
                modifier = Modifier.weight(1f),
                singleLine = true,
                textStyle = MaterialTheme.typography.labelSmall,
            )
            Spacer(Modifier.width(Space.xs))
            Button(onClick = { loadTyped() }) {
                Text(tr("Buka", "Open", "開く"))
            }
            Spacer(Modifier.width(Space.xs))
            OutlinedButton(onClick = { webState.value?.reload() }) { Text("↻") }
        }
        Spacer(Modifier.height(Space.xs))
        Row(horizontalArrangement = Arrangement.spacedBy(Space.sm)) {
            OutlinedButton(onClick = {
                url = WEBGL_DEFAULT_URL
                webState.value?.loadUrl(WEBGL_DEFAULT_URL)
            }) { Text("Rustudio Web") }
            OutlinedButton(onClick = {
                webState.value?.loadDataWithBaseURL(
                    null,
                    WEBGL_TEST_HTML,
                    "text/html",
                    "utf-8",
                    null,
                )
            }) { Text(tr("Tes WebGL", "WebGL test", "WebGL テスト")) }
        }
        Spacer(Modifier.height(Space.xs))
        Text(
            glStatus,
            style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
            color = clay.accent,
        )
        Spacer(Modifier.height(Space.sm))

        AndroidView(
            factory = { ctx ->
                WebView(ctx).apply {
                    webViewClient = object : WebViewClient() {
                        override fun onPageFinished(view: WebView?, finishedUrl: String?) {
                            super.onPageFinished(view, finishedUrl)
                            if (finishedUrl != null && finishedUrl.startsWith("http")) {
                                urlState.value = finishedUrl
                            }
                            view?.evaluateJavascript(WEBGL_PROBE_JS) { result ->
                                val clean = result?.trim()?.trim('"').orEmpty()
                                if (clean.isNotBlank()) glState.value = clean
                            }
                        }
                    }
                    settings.apply {
                        javaScriptEnabled = true
                        domStorageEnabled = true
                        databaseEnabled = true
                        loadWithOverviewMode = true
                        useWideViewPort = true
                        mixedContentMode = WebSettings.MIXED_CONTENT_ALWAYS_ALLOW
                        mediaPlaybackRequiresUserGesture = false
                        setSupportZoom(true)
                        builtInZoomControls = true
                        displayZoomControls = false
                    }
                    loadUrl(WEBGL_DEFAULT_URL)
                }.also { webState.value = it }
            },
            modifier = Modifier.fillMaxWidth().weight(1f),
        )
    }

    DisposableEffect(Unit) {
        onDispose { webState.value?.destroy() }
    }
}
