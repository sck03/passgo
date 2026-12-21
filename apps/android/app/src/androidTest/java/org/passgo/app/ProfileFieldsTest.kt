package org.passgo.app

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ProfileFieldsTest {
    @Test fun sectionsConfirmationsAndSecretsFollowCoreMetadata() {
        fun field(key: String, section: String, value: String, sensitive: Boolean = false, removable: Boolean = false) =
            JSONObject().put("key",key).put("section",section).put("group","任意翻译名称").put("value",value)
                .put("sensitive",sensitive).put("removable",removable)
        val profile=JSONObject().put("fields",JSONArray(listOf(
            field("subscription.enabled","subscription","true",removable=true),
            field("profile_source.enabled","profile_source","true",removable=true),
            field("nodes.0.token","nodes","",sensitive=true),
            field("proxy_groups.0.name","proxy_groups","first")
        )))
        val changes=mapOf("subscription.enabled" to "false","profile_source.enabled" to "false","nodes.0.token" to "ab".repeat(32))
        assertEquals(listOf("subscription","profile_source"),ProfileFields.removals(profile,changes))
        assertFalse(ProfileFields.overlay(profile,changes).containsKey("nodes.0.token"))
        assertTrue(ProfileFields.overlay(profile,changes,true).containsKey("nodes.0.token"))
        assertEquals("节点组",ProfileFields.category("proxy_groups"))
        assertEquals("其他",ProfileFields.category("future_section"))
    }
}
