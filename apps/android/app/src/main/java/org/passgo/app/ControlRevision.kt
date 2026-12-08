package org.passgo.app

/** Main-thread state ownership for independent reads, writes and measurements. */
internal class ControlRevision {
    data class Ticket(val handle: Long, val revision: Long)
    private var revision = 0L
    fun capture(handle: Long) = Ticket(handle, revision)
    fun advance() { revision++ }
    fun isCurrent(ticket: Ticket, handle: Long) = ticket.handle == handle && ticket.revision == revision
}
