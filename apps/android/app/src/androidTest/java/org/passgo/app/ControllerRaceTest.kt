package org.passgo.app

import kotlinx.coroutines.*
import org.json.JSONObject
import org.json.JSONArray
import org.junit.Assert.*
import org.junit.Test

class ControllerRaceTest {
    private fun snapshot(generation: Int = 1) = JSONObject()
        .put("instance", "fixture").put("generation", generation)
        .put("network_generation", 1).put("sequence", generation)
        .put("running", true)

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

    private fun resumeWithOutstanding(kind: Int) = runBlocking {
        val delayed = CompletableDeferred<JSONObject>()
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Unconfined)
        var requests = 0
        val transport = object : ControlTransport {
            override suspend fun request(command: JSONObject): JSONObject {
                requests++
                return delayed.await()
            }
            override suspend fun poll(current: JSONObject?, full: Boolean) = snapshot(3)
        }
        try {
            val controller = ClientController(transport, scope, { 7L }, { kind })
            controller.refresh(true)
            controller.send(if (kind == 1) "diagnostics" else "test_node")
            if (kind == 1) controller.send("flow_page")
            controller.foreground()
            assertFalse(controller.fresh)
            delayed.complete(snapshot(4))
            assertFalse(controller.fresh)
            assertEquals(3, controller.state!!.getInt("generation"))
            assertEquals(1, requests)
            assertFalse(controller.measuring)
            controller.refresh(true)
            assertTrue(controller.fresh)
        } finally {
            scope.cancel()
        }
    }

    @Test fun foregroundRejectsEarlierReadsAndDiscardsQueuedReads() { resumeWithOutstanding(1) }
    @Test fun foregroundRejectsEarlierMeasurements() { resumeWithOutstanding(2) }

    @Test fun connectionsExplicitlyReadTheFirstPageAndKeepTheCurrentCursor() = runBlocking {
        val requests = mutableListOf<JSONObject>()
        val transport = object : ControlTransport {
            override suspend fun request(command: JSONObject): JSONObject {
                requests.add(command)
                return JSONObject().put("health", snapshot().put("active_flows", 0)
                    .put("application_upload_bytes", 0).put("application_download_bytes", 0))
                    .put("flows", JSONArray()).put("after", command.opt("after") ?: JSONObject.NULL)
                    .put("next", JSONObject.NULL)
            }
            override suspend fun poll(current: JSONObject?, full: Boolean) = snapshot()
        }
        val controller = ClientController(transport, this, { 7L }, { 1 })
        controller.refresh(true)
        controller.refresh(true, connections = true)
        assertEquals("flow_page", requests[0].getString("type"))
        assertTrue(requests[0].isNull("after"))
        assertEquals("fixture", requests[0].getString("expected_instance"))
        assertEquals(1, requests[0].getInt("expected_generation"))
        controller.send("flow_page", mapOf("after" to 8))
        controller.refresh(true, connections = true)
        assertEquals(8, requests[1].getInt("after"))
        assertEquals(8, requests[2].getInt("after"))
    }
    @Test fun endpointSearchUsesProvidedMetadataAndFormatsIpv6() {
        val endpoints = JSONObject().put("target", JSONObject().put("host", "2001:db8::1").put("port", 443))
            .put("source", JSONObject().put("host", "192.0.2.7").put("port", 12345))
            .put("connected_peer", "[2001:db8::2]:443")
        val flow = JSONObject().put("endpoints", endpoints)
        assertEquals("[2001:db8::1]:443", Diagnostics.endpoint(endpoints.getJSONObject("target")))
        assertTrue(Diagnostics.matches(flow, "192.0.2.7"))
        assertTrue(Diagnostics.matches(flow, "2001:db8::2"))
        flow.remove("endpoints")
        assertFalse(Diagnostics.matches(flow, "2001:db8::2"))
    }
}
