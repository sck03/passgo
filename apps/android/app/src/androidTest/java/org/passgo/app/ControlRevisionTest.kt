package org.passgo.app

import org.junit.Assert.*
import org.junit.Test

class ControlRevisionTest {
    @Test fun lateReadAndWriteFailuresDoNotEraseConfirmedOrReconnectedState() {
        val state = ControlRevision()
        val read = state.capture(7)
        val write = state.capture(7)
        assertTrue(state.isCurrent(read, 7))
        state.published() // A separate read confirms a new display, not this write.
        assertFalse(state.isCurrent(read, 7))
        assertFalse(state.isCurrent(write, 7))
        assertTrue(state.belongsToWrite(write, 7))
        val current = state.capture(7)
        assertFalse(state.isCurrent(current, 8)) // Service has restarted.
        assertTrue(state.isCurrent(current, 7))
        state.advance() // A current failure invalidates its view exactly once.
        assertFalse(state.isCurrent(current, 7))
        assertFalse(state.belongsToWrite(current, 7))
    }
}
