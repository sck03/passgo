package org.passgo.app

import org.json.JSONArray

/** Metadata only; the core continues to negotiate each selected path. */
internal object Protocols {
    private val labels by lazy {
        val catalog = JSONArray(String(Native.protocolCatalog()))
        (0 until catalog.length()).associate { index ->
            val entry = catalog.getJSONObject(index)
            entry.getString("key") to entry.getString("label")
        }
    }
    val keys by lazy { labels.keys.toList() }
    fun label(key: String): String = labels[key.lowercase()] ?: key
}
