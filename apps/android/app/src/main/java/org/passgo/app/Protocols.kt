package org.passgo.app

import org.json.JSONArray

/** Metadata only; the core continues to negotiate each selected path. */
internal object Protocols {
    private val catalog by lazy { JSONArray(String(Native.protocolCatalog())) }
    val keys: List<String> by lazy { (0 until catalog.length()).map { catalog.getJSONObject(it).getString("key") } }
    fun label(key: String): String = (0 until catalog.length()).map { catalog.getJSONObject(it) }
        .firstOrNull { it.getString("key") == key }?.getString("label") ?: key
}
