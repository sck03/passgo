package org.passgo.app

import kotlinx.coroutines.*
import org.json.JSONObject
import org.json.JSONArray
import org.junit.Assert.*
import org.junit.Test

class ControllerRaceTest {
    @Test fun sharedEndpointPageContract() {
        val vectors = checkNotNull(javaClass.getResourceAsStream("/flow-pages.json")).bufferedReader()
            .use { JSONObject(it.readText()) }
        val base = vectors.getJSONObject("base")
        val cases = vectors.getJSONArray("cases")
        repeat(cases.length()) { index ->
            val case = cases.getJSONObject(index)
            val health = base.copyFields()
            val changes = case.getJSONObject("health")
            changes.keys().forEach { health.put(it, changes.get(it)) }
            val ids = case.getJSONArray("ids")
            val rows = JSONArray()
            repeat(ids.length()) { i ->
                val row = JSONObject().put("id", ids.getLong(i))
                if (!case.getBoolean("redacted")) row.put("endpoints", JSONObject())
                rows.put(row)
            }
            val page = case.put("flows", rows).put("health", health)
            val accepted = runCatching { ConnectionPage.merge(base, page, vectors.getLong("requested")) }.isSuccess
            assertEquals(case.getString("name"), case.getBoolean("valid"), accepted)
        }
    }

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
                    .put("application_upload_rate", JSONObject.NULL).put("application_download_rate", JSONObject.NULL)
                    .put("application_upload_bytes", 0).put("application_download_bytes", 0))
                    .put("flows", JSONArray()).put("after", command.opt("after") ?: JSONObject.NULL)
                    .put("next", JSONObject.NULL)
            }
            override suspend fun poll(current: JSONObject?, full: Boolean) = snapshot()
        }
        val controller = ClientController(transport, CoroutineScope(coroutineContext + Dispatchers.Unconfined), { 7L }, { 1 })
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
    @Test fun secondPageSurvivesPeriodicRefreshAndConfirmedCloseButNotNewScope() = runBlocking {
        var network = 1
        var running = true
        var polls = 0
        var closes = 0
        var fail = false
        val cursors = mutableListOf<Long?>()
        fun base() = snapshot().put("network_generation", network).put("running", running)
            .put("sequence", polls + closes).put("catalog", "version-$polls")
            .put("flows", JSONArray().apply { repeat(9 - closes) { put(JSONObject().put("id", it + 1)) } })
        val transport = object : ControlTransport {
            override suspend fun poll(current: JSONObject?, full: Boolean): JSONObject {
                assertTrue(full)
                polls++
                return base()
            }
            override suspend fun request(command: JSONObject): JSONObject {
                if (command.getString("type") == "close_flow") {
                    assertEquals(8, command.getInt("flow_id"))
                    closes++
                    return base()
                }
                assertEquals("flow_page", command.getString("type"))
                val after = (command.opt("after") as? Number)?.toLong()
                cursors += after
                check(!fail)
                val ids = if (after == null) 1..7 else (8 + closes)..9
                return JSONObject().put("health", base().put("active_flows", 9 - closes)
                    .put("application_upload_rate", 5).put("application_download_rate", 7)
                    .put("application_upload_bytes", 100).put("application_download_bytes", 200))
                    .put("flows", JSONArray().apply { ids.forEach {
                        put(JSONObject().put("id", it).put("endpoints", JSONObject().put("ingress", "fixture")))
                    } }).put("after", after ?: JSONObject.NULL).put("next", if (after == null) 7 else JSONObject.NULL)
            }
        }
        val controller = ClientController(transport, CoroutineScope(coroutineContext + Dispatchers.Unconfined),
            { 7L }, { if (it == "close_flow") 0 else 1 })
        controller.refresh(true, connections = true)
        controller.send("flow_page", mapOf("after" to 7))
        repeat(3) {
            controller.refresh(false)
            controller.refresh(true)
        }
        assertEquals(4, polls)
        assertEquals("version-4", controller.state!!.getString("catalog"))
        assertTrue(cursors.drop(1).all { it == 7L })
        val previous = controller.connectionPage!!
        assertEquals(2, previous.getJSONArray("flows").length())
        fail = true
        controller.send("close_flow", mapOf("flow_id" to 8))
        assertFalse(controller.fresh)
        assertTrue(controller.connectionNotice.contains("已受理"))
        assertSame(previous, controller.connectionPage)
        controller.send("close_flow", mapOf("flow_id" to 8))
        assertEquals(1, closes)
        fail = false
        controller.refresh(true, manual = true)
        assertTrue(controller.fresh)
        assertEquals(7L, cursors.last())
        val rows = controller.connectionPage!!.getJSONArray("flows")
        assertEquals(1, rows.length())
        assertEquals(9, rows.getJSONObject(0).getInt("id"))
        assertTrue(rows.getJSONObject(0).has("endpoints"))
        network++
        controller.refresh(false)
        assertFalse(controller.fresh)
        assertNull(controller.connectionPage)
        controller.refresh(true)
        assertNull(cursors.last())
        controller.send("flow_page", mapOf("after" to 7))
        running = false
        controller.refresh(true)
        assertNull(cursors.last())
        val reads = cursors.size
        controller.refresh(true, connections = false)
        assertNull(controller.connectionPage)
        assertEquals(reads, cursors.size)
        assertEquals(1, closes)
    }

    @Test fun healthAndEndpointPagesRefreshRatesWhileTotalsAreIdle() {
        val base = snapshot().put("application_upload_rate", 99)
        val sample = snapshot().put("active_flows", 3)
            .put("application_upload_bytes", 100).put("application_download_bytes", 200)
            .put("application_upload_rate", 5).put("application_download_rate", 7)
        val latest = requireNotNull(base.withCounters(sample))
        assertEquals(99, base.getInt("application_upload_rate"))
        assertEquals(5, latest.getInt("application_upload_rate"))
        assertNull(latest.withCounters(sample))
        sample.put("application_download_rate", 0).put("application_upload_rate", JSONObject.NULL)
        val page = JSONObject().put("health", sample).put("after", 7).put("flows", JSONArray())
        val idle = ConnectionPage.merge(latest, page, 7)
        assertEquals(0, idle.getInt("application_download_rate"))
        assertTrue(idle.isNull("application_upload_rate"))
        assertNull(idle.withCounters(sample))
        assertEquals(7, latest.getInt("application_download_rate"))
    }
    @Test fun staleSequenceAndUnrequestedCursorCannotReplaceAnEndpointPage() {
        val base = snapshot(2)
        val health = snapshot(2).put("active_flows", 2).put("application_upload_bytes", 0)
            .put("application_upload_rate", JSONObject.NULL).put("application_download_rate", JSONObject.NULL)
            .put("application_download_bytes", 0)
        val page = JSONObject().put("health", health).put("after", 7).put("flows", JSONArray())
        assertTrue(runCatching { ConnectionPage.merge(base, page, 9) }.isFailure)
        health.put("sequence", 1)
        assertTrue(runCatching { ConnectionPage.merge(base, page, 7) }.isFailure)
        assertFalse(base.has("flows_total"))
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
