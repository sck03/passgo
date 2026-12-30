package org.passgo.app

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class NodeCredentialsTest {
    private val token = "ab".repeat(32)
    private fun payload(name: String) = JSONObject().put(name, token).toString()

    @Test fun utf8LimitsApplyToInputAndCredentialNames() {
        assertTrue(NodeCredentials.accepts("a".repeat(NodeCredentials.MAX_BYTES)))
        assertFalse(NodeCredentials.accepts("a".repeat(NodeCredentials.MAX_BYTES + 1)))
        assertTrue(NodeCredentials.accepts("密".repeat(NodeCredentials.MAX_BYTES / 3)))
        assertFalse(NodeCredentials.accepts("密".repeat(NodeCredentials.MAX_BYTES / 3 + 1)))
        val valid = payload("密".repeat(42) + "ab")
        assertArrayEquals(valid.toByteArray(Charsets.UTF_8), NodeCredentials.encode(valid))
        val maximum = valid + " ".repeat(NodeCredentials.MAX_BYTES - valid.toByteArray(Charsets.UTF_8).size)
        assertArrayEquals(valid.toByteArray(Charsets.UTF_8), NodeCredentials.encode(maximum))
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(maximum + " ") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(payload("密".repeat(43))) }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(" ".repeat(NodeCredentials.MAX_BYTES + 1)) }
    }

    @Test fun credentialsRemainBoundedHexObjects() {
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("{}") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(payload("token").replace(token, "a".repeat(63))) }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(payload("token").replace(token, "g".repeat(64))) }
        val values = JSONObject()
        repeat(16) { values.put("token-$it", token) }
        NodeCredentials.encode(values.toString())
        values.put("extra", token)
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(values.toString()) }
    }

    @Test fun storageContainsOnlyOneCanonicalStringObject() {
        val encoded = NodeCredentials.encode("{'token':'$token'}")
        assertEquals(payload("token"), String(encoded, Charsets.UTF_8))
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode(payload("token") + " {}") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("{\"token\":true}") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("{\"token\":123}") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("{\"token\":null}") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("{\"token\":{}}") }
        assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("[]") }
        val failure = assertThrows(IllegalArgumentException::class.java) { NodeCredentials.encode("{\"$token\":") }
        assertFalse(failure.message.orEmpty().contains(token))
        assertNull(failure.cause)
    }
}
