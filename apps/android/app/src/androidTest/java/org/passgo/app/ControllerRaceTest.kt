package org.passgo.app

import kotlinx.coroutines.*
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ControllerRaceTest {
    private fun snapshot(generation: Int = 1) = JSONObject()
        .put("instance", "fixture").put("generation", generation)
        .put("network_generation", 1).put("sequence", generation)

    private fun race(readBeforeWrite: Boolean) = runBlocking {
        val read = CompletableDeferred<JSONObject>()
        val write = CompletableDeferred<JSONObject>()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        var reconciled = 0
        val transport = object : ControlTransport {
            override suspend fun request(command: JSONObject): JSONObject = when (command.getString("type")) {
                "diagnostics" -> read.await()
                "upload_limit" -> write.await()
                else -> { reconciled++; snapshot(2) }
            }
            override suspend fun poll(current: JSONObject?, full: Boolean) = snapshot()
        }
        val controller = ClientController(transport, scope, { 7L }, { if (it == "diagnostics") 1 else 0 })
        controller.refresh(true)
        if (readBeforeWrite) controller.send("diagnostics")
        controller.send("upload_limit")
        if (!readBeforeWrite) controller.send("diagnostics")
        read.complete(snapshot())
        assertEquals(1, controller.state!!.getInt("generation"))
        write.completeExceptionally(IllegalStateException("write reply lost"))
        assertEquals(1, reconciled)
        assertEquals(2, controller.state!!.getInt("generation"))
        assertEquals("write reply lost", controller.error)
        assertFalse(controller.pending)
        assertTrue(controller.fresh)
        scope.cancel()
    }

    @Test fun diagnosticsSurviveOrdinaryReadsOnlyWithinTheSameNetwork() = runBlocking {
        fun ordinary() = snapshot().put("resources", JSONObject())
        fun diagnostic() = ordinary().apply {
            put("backpressure", JSONObject().put("sampled_at", "fixture"))
            getJSONObject("resources").put("remote", JSONObject().put("node", "loopback"))
        }
        var result = diagnostic()
        val transport = object : ControlTransport {
            override suspend fun request(command: JSONObject) = result
            override suspend fun poll(current: JSONObject?, full: Boolean) = result
        }
        val controller = ClientController(transport, this, { 7L }, { 1 })
        controller.refresh(true)
        result = ordinary()
        controller.refresh(true)
        assertEquals("loopback", controller.state!!.getJSONObject("resources").getJSONObject("remote").getString("node"))
        result = ordinary().put("backpressure", JSONObject())
        controller.refresh(true)
        assertTrue(controller.state!!.getJSONObject("resources").isNull("remote"))
        result = diagnostic()
        controller.refresh(true)
        result = ordinary().put("network_generation", 2)
        controller.refresh(true)
        assertTrue(controller.state!!.isNull("backpressure"))
        assertTrue(controller.state!!.getJSONObject("resources").isNull("remote"))
    }

    @Test fun oldReadCannotInvalidateMutationFailureReconciliation() { race(true) }
    @Test fun displayDuringMutationDoesNotAcknowledgeTheMutation() { race(false) }
}
