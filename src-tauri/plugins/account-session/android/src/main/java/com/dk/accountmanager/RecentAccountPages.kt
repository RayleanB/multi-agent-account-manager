package com.dk.accountmanager

import android.app.ActivityManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.MutableContextWrapper
import android.content.res.Configuration
import android.graphics.Bitmap
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.webkit.WebViewCompat

internal object RecentAccountPages : ComponentCallbacks2 {
    private const val MAX_ACCOUNT_PAGES = 2
    private const val IDLE_TIMEOUT_MS = 120_000L
    private data class Entry(val view: WebView, val expiresAt: Long, val fingerprint: String, val hasProxy: Boolean)

    private val pages = linkedMapOf<Pair<String, String>, Entry>()
    private val handler = Handler(Looper.getMainLooper())
    private val expire = Runnable { trim(MAX_ACCOUNT_PAGES) }
    private var memoryManager: ActivityManager? = null

    private val parkedClient = object : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) =
            request.isForMainFrame

        override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) = discardView(view)

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            discardView(view)
            return true
        }
    }

    private fun canRetain(context: Context): Boolean {
        val app = context.applicationContext
        val manager = memoryManager ?: app.getSystemService(ActivityManager::class.java).also {
            memoryManager = it
            app.registerComponentCallbacks(this)
        }
        return !manager.isLowRamDevice && !ActivityManager.MemoryInfo().also(manager::getMemoryInfo).lowMemory
    }

    private fun isReusable(view: WebView, spec: AndroidAccountSessionSpec): Boolean {
        val uri = view.url?.let(Uri::parse) ?: return false
        val entryHost = Uri.parse(spec.entryUrl).host ?: return false
        return AccountSessionCoordinator.hostMatchesAllowed(uri, listOf(entryHost)) &&
            AccountSessionCoordinator.hostMatchesAllowed(uri, spec.allowedHosts) &&
            runCatching { WebViewCompat.getProfile(view).name == spec.uuid }.getOrDefault(false)
    }

    // 指纹由 Rust 按有效路由身份计算（代理配置/池候选/订阅 outbound/中转），
    // 本地代理 URL 不变时上游换节点也能检出；为空一律不可复用。
    fun fingerprint(spec: AndroidAccountSessionSpec): String = spec.proxyFingerprint.orEmpty()

    // 停放的代理页被销毁后回调：全局代理 override 需随之清除。
    var onProxyPageDiscarded: (() -> Unit)? = null

    fun hasParkedProxyPage(): Boolean = pages.values.any { it.hasProxy }

    // 打开新账号前销毁不匹配停放页（不同账号或指纹不同），
    // 保证全局代理切换前旧代理页已销毁，不串出口。
    fun discardMismatched(spec: AndroidAccountSessionSpec) {
        val fp = fingerprint(spec)
        val doomed = pages.entries.filter {
            it.key != (spec.providerId to spec.uuid) || it.value.fingerprint != fp
        }.map { it.key }
        var proxyGone = false
        for (key in doomed) {
            val entry = pages.remove(key) ?: continue
            if (entry.hasProxy) proxyGone = true
            entry.view.destroy()
        }
        if (proxyGone && !hasParkedProxyPage()) onProxyPageDiscarded?.invoke()
    }

    fun take(context: Context, spec: AndroidAccountSessionSpec): WebView? {
        if (!canRetain(context)) {
            trim(0)
            return null
        }
        trim(MAX_ACCOUNT_PAGES)
        val entry = pages.remove(spec.providerId to spec.uuid)
        val view = entry?.view
        trim(MAX_ACCOUNT_PAGES - 1)
        if (view == null) return null
        if (spec.isColdStart || fingerprint(spec).isEmpty() || entry.fingerprint != fingerprint(spec) || !isReusable(view, spec)) {
            view.destroy()
            return null
        }
        return view
    }

    fun park(view: WebView, spec: AndroidAccountSessionSpec) {
        if (!canRetain(view.context)) {
            trim(0)
            view.destroy()
            return
        }
        if (fingerprint(spec).isEmpty() || !isReusable(view, spec)) {
            view.destroy()
            return
        }
        view.webViewClient = parkedClient
        view.onPause()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            view.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_WAIVED, true)
        }
        val context = view.context as MutableContextWrapper
        context.baseContext = context.applicationContext
        val key = spec.providerId to spec.uuid
        pages.remove(key)?.view?.destroy()
        val idleMs = if (spec.proxyUrl.isNullOrBlank()) IDLE_TIMEOUT_MS else 300_000L
        pages[key] = Entry(view, SystemClock.elapsedRealtime() + idleMs, fingerprint(spec), !spec.proxyUrl.isNullOrBlank())
        trim(MAX_ACCOUNT_PAGES)
    }

    fun discardProfile(uuid: String) {
        var proxyGone = false
        pages.keys.filter { it.second == uuid }.forEach {
            val entry = pages.remove(it) ?: return@forEach
            if (entry.hasProxy) proxyGone = true
            entry.view.destroy()
        }
        if (proxyGone && !hasParkedProxyPage()) onProxyPageDiscarded?.invoke()
    }

    fun discardAll() = trim(0)

    private fun discardView(view: WebView) {
        val key = pages.entries.firstOrNull { it.value.view === view }?.key ?: return
        val entry = pages.remove(key)
        view.destroy()
        if (entry?.hasProxy == true && !hasParkedProxyPage()) onProxyPageDiscarded?.invoke()
    }

    private fun trim(limit: Int) {
        handler.removeCallbacks(expire)
        while (pages.isNotEmpty()) {
            val first = pages.entries.first()
            val remaining = first.value.expiresAt - SystemClock.elapsedRealtime()
            if (pages.size <= limit && remaining > 0) {
                handler.postDelayed(expire, remaining)
                return
            }
            pages.remove(first.key)
            val wasProxy = first.value.hasProxy
            first.value.view.destroy()
            if (wasProxy && !hasParkedProxyPage()) onProxyPageDiscarded?.invoke()
        }
    }

    override fun onTrimMemory(level: Int) {
        if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) trim(0)
    }

    override fun onLowMemory() = trim(0)
    override fun onConfigurationChanged(newConfig: Configuration) = trim(0)
}
