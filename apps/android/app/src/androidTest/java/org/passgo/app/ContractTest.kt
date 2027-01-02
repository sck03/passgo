package org.passgo.app

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ContractTest {
    @Test fun controlRequestsUseTheCurrentContractAndKeepPreconditions() {
        val command = JSONObject().put("type", "diagnostics")
            .put("expected_instance", "fixture").put("expected_generation", 7)
        val request = JSONObject(String(CoreControl.encode(command)))
        assertEquals(4, request.getInt("version"))
        assertEquals("diagnostics", request.getJSONObject("command").getString("type"))
        assertEquals("fixture", request.getJSONObject("command").getString("expected_instance"))
        assertEquals(7, request.getJSONObject("command").getInt("expected_generation"))
    }

    @Test fun neverInferProtocolAvailabilityFromOrder() {
        val catalog = JSONObject("""{"protocol_catalog":[
            {"key":"quota","label":"Quota","selection":{"enabled":false,"selectable":false,"reason":"PROTOCOL_PORTS_REQUIRED"}},
            {"key":"anchor","label":"Anchor","selection":{"enabled":false,"selectable":true}},
            {"key":"other","label":"Other"}]}""")
        val options = Protocols.options(catalog)
        assertFalse(options[0].selectable)
        assertTrue(options[0].status.contains("专用端口"))
        assertTrue(options[1].selectable)
        assertTrue(options[1].status.contains("可添加"))
        assertFalse(options[2].selectable)
        assertTrue(Protocols.options(JSONObject()).isEmpty())
    }

    @Test fun recordsAreSeparateFromBusinessPacketsAndUnknownsRemainUnknown() {
        val flow = JSONObject("""{"carrier":"H2","mode":"stream-dgram","endpoints":{"network":"udp"}}""")
        assertTrue(Diagnostics.datagrams(flow).contains("未采集"))
        flow.put("udp", JSONObject("""{"dropped":4,"fair_share_dropped":2,"received":10}"""))
        val h2 = Diagnostics.datagrams(flow)
        assertTrue(h2.contains("回包丢弃 4"))
        assertTrue(h2.contains("流内封装"))
        assertFalse(h2.contains("H3"))
        flow.put("carrier", "H3").put("datagrams", JSONObject("""{"received":14,"detail":{"byte_dropped":1}}"""))
        val h3 = Diagnostics.datagrams(flow)
        assertTrue(h3.contains("回包入队 10") && h3.contains("匹配 14"))
        assertTrue(h3.contains("字节不足 1") && h3.contains("请求关闭 未知"))
    }

    @Test fun resourceCountsKeepLargeValuesAndMissingQuotasStayUnknown() {
        val resources = JSONObject("""{"flows_used":4294967297,"flows_limit":4294967296,
            "streams_per_connection":4294967298,"remote":{"capacity":{"global_limit":4294967299}}}""")
        val display = Diagnostics.resources(JSONObject().put("resources", resources))
        assertTrue(display.contains("业务 4294967297 条") && display.contains("配额 4294967296"))
        assertTrue(display.contains("4294967298 条业务") && display.contains("配额 4294967299"))
        assertTrue(display.contains("当前身份 未知 条（配额 未知）"))
        resources.getJSONObject("remote").getJSONObject("capacity")
            .put("device_limit", JSONObject.NULL).put("device_pending_used", 0)
            .put("device_pending_limit", 0).put("tcp", 4294967298L)
        val remote = Diagnostics.resources(JSONObject().put("resources", resources))
        assertTrue(remote.contains("配额 共享") && remote.contains("本设备 0 / 不排队"))
        assertTrue(remote.contains("TCP 4294967298"))
        resources.put("flows_limit", 0)
        assertTrue(Diagnostics.resources(JSONObject().put("resources", resources)).contains("可选配额 未设置"))
    }

    @Test fun onlyRelatedEventsAreGroupedAndTheOriginalCodeSurvives() {
        val events = JSONObject("""{"events":[{"reason":"ANCHOR_RECOVERY_TIMEOUT","flow_id":8},
            {"reason":"EXPIRED"},{"reason":"EXPIRED stage=recovery","flow_id":8}]}""")
        val lines = Diagnostics.events(events).lines()
        assertEquals(2, lines.size)
        assertTrue(lines.first().contains("恢复期限") && lines.first().contains("ANCHOR_RECOVERY_TIMEOUT"))
        assertFalse(lines.last().contains("恢复"))
    }
}
