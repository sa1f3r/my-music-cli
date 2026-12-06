package dev.sa1f3r.music

import android.content.Context
import android.graphics.Typeface

/** Cascadia Mono, the Windows Terminal font (variable: one file, any weight). */
object Fonts {
    private const val FILE = "fonts/CascadiaMono.ttf"
    private var regular: Typeface? = null
    private var bold: Typeface? = null

    fun regular(context: Context): Typeface =
        regular ?: load(context, 400).also { regular = it }

    fun bold(context: Context): Typeface =
        bold ?: load(context, 700).also { bold = it }

    private fun load(context: Context, weight: Int): Typeface =
        runCatching {
            Typeface.Builder(context.assets, FILE)
                .setFontVariationSettings("'wght' $weight")
                .build()
        }.getOrNull() ?: Typeface.create(Typeface.MONOSPACE, if (weight >= 600) Typeface.BOLD else Typeface.NORMAL)
}
