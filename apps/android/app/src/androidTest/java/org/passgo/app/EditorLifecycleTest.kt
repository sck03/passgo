package org.passgo.app

import androidx.lifecycle.ViewModelProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class EditorLifecycleTest {
    @Test fun dirtyDraftsAndHistorySurviveActivityRecreation() {
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { activity ->
                val models = ViewModelProvider(activity)
                models[RuleEditorState::class.java].apply {
                    visible.value = true
                    draft.value = JSONObject().put("revision", "fixture")
                    values["name"] = "未保存规则"
                    undo.add("{\"name\":\"before\"}")
                }
                models[NetworkEditorState::class.java].values["tun.mtu"] = "1400"
                models[ImportEditorState::class.java].url.value = "https://example.invalid/profile"
                models[ImportEditorState::class.java].backup.value = "pending backup".toByteArray()
            }
            scenario.recreate()
            scenario.onActivity { activity ->
                val models = ViewModelProvider(activity)
                models[RuleEditorState::class.java].apply {
                    assertTrue(visible.value)
                    assertEquals("fixture", draft.value!!.getString("revision"))
                    assertEquals("未保存规则", values["name"])
                    assertEquals(1, undo.size)
                    // Cancel clears only this editor's uncommitted draft.
                    draft.value = null; values.clear(); undo.clear(); visible.value = false
                }
                assertEquals("1400", models[NetworkEditorState::class.java].values["tun.mtu"])
                assertEquals("https://example.invalid/profile", models[ImportEditorState::class.java].url.value)
                assertEquals("pending backup", models[ImportEditorState::class.java].backup.value!!.toString(Charsets.UTF_8))
            }
        }
    }
}
