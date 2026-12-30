package dev.sa1f3r.music

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.util.TypedValue
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.LinearLayout
import android.widget.TextView
import java.io.File

/**
 * Sign-in to YouTube on Google's own page, the same as in a browser: the user types their
 * login there, the app never sees it. Once Google sends the page on to music.youtube.com, the
 * account's YouTube cookies are written as a cookies.txt and handed to the player, which uses
 * them like an imported cookies.txt on the PC.
 */
class LoginActivity : Activity() {
    private lateinit var web: WebView
    private var done = false

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.statusBarColor = BG
        window.navigationBarColor = BG

        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(BG)
            setPadding(dp(8), dp(6), dp(16), dp(6))
        }
        bar.addView(text("‹", 26f, Color.WHITE).apply {
            setPadding(dp(14), dp(4), dp(18), dp(4))
            setOnClickListener { finish() }
        })
        bar.addView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(text("Вход в YouTube", 17f, Color.WHITE))
            addView(text("страница Google · пароль видит только Google", 12f, DIM))
        })

        val cookies = CookieManager.getInstance()
        cookies.setAcceptCookie(true)
        // A fresh sign-in: no leftovers of an account signed in before.
        cookies.removeAllCookies(null)
        cookies.flush()

        web = WebView(this).apply {
            settings.javaScriptEnabled = true
            settings.domStorageEnabled = true
            setBackgroundColor(Color.WHITE)
            webViewClient = object : WebViewClient() {
                override fun onPageFinished(view: WebView, url: String) = check(url)
            }
        }
        cookies.setAcceptThirdPartyCookies(web, true)

        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(BG)
            fitsSystemWindows = true
            addView(bar, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
            addView(web, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
        })
        web.loadUrl(SIGN_IN)
    }

    /** Signed in once the page is on YouTube with the account's session cookie. */
    private fun check(url: String) {
        if (done) return
        val host = Uri.parse(url).host ?: return
        if (host != "youtube.com" && !host.endsWith(".youtube.com")) return
        val raw = CookieManager.getInstance().getCookie("https://music.youtube.com") ?: return
        val pairs = raw.split(";").mapNotNull {
            val cookie = it.trim()
            val eq = cookie.indexOf('=')
            if (eq <= 0) null else cookie.substring(0, eq) to cookie.substring(eq + 1)
        }
        if (pairs.none { it.first == "SAPISID" || it.first == "__Secure-3PAPISID" }) return
        done = true
        // Expiry is not exposed by the web view; Google's session cookies live about two years.
        val expires = System.currentTimeMillis() / 1000 + 400L * 24 * 3600
        val text = buildString {
            append("# Netscape HTTP Cookie File\n")
            for ((name, value) in pairs) {
                append(".youtube.com\tTRUE\t/\tTRUE\t$expires\t$name\t$value\n")
            }
        }
        val file = File(noBackupFilesDir, "youtube-cookies.txt")
        file.writeText(text)
        Native.signIn(file.absolutePath)
        // The player has its copy; nothing of the account stays in the web view.
        CookieManager.getInstance().removeAllCookies(null)
        finish()
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        if (web.canGoBack()) web.goBack() else super.onBackPressed()
    }

    override fun onDestroy() {
        web.destroy()
        super.onDestroy()
    }

    private fun text(value: String, sp: Float, color: Int) = TextView(this).apply {
        text = value
        setTextColor(color)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, sp)
        typeface = Fonts.regular(this@LoginActivity)
    }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).toInt()

    companion object {
        private const val BG = 0xFF0C0C0C.toInt()
        private const val DIM = 0xFF808A9C.toInt()
        private const val SIGN_IN = "https://accounts.google.com/ServiceLogin?service=youtube" +
            "&passive=true&continue=https%3A%2F%2Fmusic.youtube.com%2F"
    }
}
