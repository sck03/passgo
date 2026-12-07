package org.passgo.app

import android.os.Process
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File
import java.security.MessageDigest

/** Two invocations separated by a host force-stop; ordinary suites skip this test. */
@RunWith(AndroidJUnit4::class)
class DraftProcessTest {
    @Test fun privateDraftAcrossProcessDeath() {
        val phase=InstrumentationRegistry.getArguments().getString("draftPhase")
        assumeTrue(phase=="write" || phase=="read")
        val context=InstrumentationRegistry.getInstrumentation().targetContext
        val root=File(context.filesDir,"draft-process-test").apply { mkdirs() }
        val path=File(root,"client.toml")
        fun call(action:JSONObject):JSONObject {
            val input=JSONObject().put("version",1).put("action",action).toString().toByteArray()
            val response=JSONObject(String(Native.profile(path.path.toByteArray(),input)))
            assertTrue(response.toString(),response.isNull("error"));return response
        }
        fun hash()=MessageDigest.getInstance("SHA-256").digest(path.readBytes()).joinToString(""){"%02x".format(it)}
        if(phase=="write") {
            path.writeText("""
                listen=["127.0.0.1:0"]
                [[nodes]]
                name="fixture"
                host="127.0.0.1"
                port=9
                server_name="localhost"
                token_env="FIXTURE"
            """.trimIndent())
            val revision=call(JSONObject().put("type","inspect")).getJSONObject("profile").getString("revision")
            assertEquals("draft_saved",call(JSONObject().put("type","save_draft").put("revision",revision).put("values",JSONObject().put("nodes.0.name","process-recovery"))).getString("outcome"))
            val rule=JSONObject().put("kind","route").put("index",JSONObject.NULL).put("document",JSONObject().put("name","recover-rule").put("action","reject")).put("selection",org.json.JSONArray())
            call(JSONObject().put("type","save_rule_draft").put("revision",revision).put("rule",rule).put("values",JSONObject()))
            File(root,"baseline").writeText(hash());File(root,"pid").writeText(Process.myPid().toString())
        } else {
            assertNotEquals("must run in a new app process",File(root,"pid").readText(),Process.myPid().toString())
            assertEquals(File(root,"baseline").readText(),hash())
            val saved=call(JSONObject().put("type","read_draft")).getJSONObject("explanation")
            assertFalse(saved.getBoolean("stale"));assertEquals("process-recovery",saved.getJSONObject("values").getString("nodes.0.name"))
            val rule=call(JSONObject().put("type","read_rule_draft")).getJSONObject("explanation")
            assertEquals("recover-rule",rule.getJSONObject("rule").getJSONObject("document").getString("name"))
            assertEquals(File(root,"baseline").readText(),hash())
            call(JSONObject().put("type","clear_draft"));call(JSONObject().put("type","clear_rule_draft"))
            assertEquals("absent",call(JSONObject().put("type","read_draft")).getJSONObject("explanation").getString("state"))
            assertTrue(root.deleteRecursively())
        }
    }
}
