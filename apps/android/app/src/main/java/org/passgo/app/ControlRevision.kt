package org.passgo.app

/** Main-thread state ownership for independent reads, writes and measurements. */
internal class ControlRevision {
    data class Ticket(val handle: Long, val write: Long, val publication: Long)
    private var write = 0L
    private var publication = 0L
    fun capture(handle: Long) = Ticket(handle, write, publication)
    fun advance() { write++; publication++ }
    fun published() { publication++ }
    fun belongsToWrite(ticket: Ticket, handle: Long) = ticket.handle == handle && ticket.write == write
    fun isCurrent(ticket: Ticket, handle: Long) = belongsToWrite(ticket, handle) && ticket.publication == publication
}
