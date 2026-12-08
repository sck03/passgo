package org.passgo.app

import org.junit.Assert.*
import org.junit.Test

class AppRoutingTest {
    @Test fun includeAndExcludeNeverMixAndSelfCannotEnterTheVpn() {
        val own = "org.passgo.app"
        for (mode in listOf("all", "include", "exclude")) {
            val allowed = mutableListOf<String>()
            val denied = mutableListOf<String>()
            AppRouting(mode, setOf("com.example.one", "com.example.two")).apply(own, { allowed.add(it) }, { denied.add(it) })
            if (mode == "include") { assertEquals(2, allowed.size); assertTrue(denied.isEmpty()); assertFalse(own in allowed) }
            else { assertTrue(allowed.isEmpty()); assertTrue(own in denied); assertEquals(if (mode == "all") 1 else 3, denied.size) }
        }
        for (value in listOf(AppRouting("include"), AppRouting("include", setOf(own)), AppRouting("exclude", setOf("bad/name")), AppRouting("unknown"))) {
            assertTrue(runCatching { value.validate(own) }.isFailure)
        }
        assertTrue(runCatching { AppRouting("include", (1..129).map { "com.example.p$it" }.toSet()).validate(own) }.isFailure)
    }
}
