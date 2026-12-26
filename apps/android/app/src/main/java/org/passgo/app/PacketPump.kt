package org.passgo.app

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import java.io.FileDescriptor

/** Bounded local batching; each OS packet keeps its own boundary and write result. */
internal object PacketPump {
    private fun retry(error: ErrnoException) = error.errno == OsConstants.EAGAIN || error.errno == OsConstants.EINTR
    private fun poll(fd: FileDescriptor, events: Int) = arrayOf(StructPollfd().apply { this.fd=fd; this.events=events.toShort() })
    fun input(fd: FileDescriptor, id: Long, mtu: Int, active: () -> Boolean) {
        val ready=poll(fd,OsConstants.POLLIN)
        val packet=ByteArray(mtu+1)
        val batch=ByteArray(65536)
        while (active()) {
            if (Os.poll(ready,250)==0) continue
            var offset=0
            var count=0
            while (active() && count<16 && batch.size-offset>=mtu+2) {
                val size=try { Os.read(fd,packet,0,packet.size) }
                    catch (error:ErrnoException) { if(retry(error)) break else throw error }
                check(size>0)
                count++
                if(size>mtu) continue
                batch[offset]=(size ushr 8).toByte();batch[offset+1]=size.toByte()
                packet.copyInto(batch,offset+2,0,size)
                offset+=size+2
            }
            if(offset>0) check(Native.inputBatch(id,batch,offset)==offset)
        }
    }
    fun output(fd: FileDescriptor, id: Long, active: () -> Boolean) {
        val ready=poll(fd,OsConstants.POLLOUT)
        val batch=ByteArray(65536)
        while(active()) {
            val total=Native.outputBatch(id,batch)
            check(total>=0)
            var offset=0
            var count=0
            while(active() && offset<total) {
                check(offset+2<=total && count++<16)
                val size=((batch[offset].toInt() and 255) shl 8) or (batch[offset+1].toInt() and 255)
                offset+=2
                check(size in 1..9000 && offset+size<=total)
                while(active()) {
                    if(Os.poll(ready,250)==0) continue
                    try { check(Os.write(fd,batch,offset,size)==size);break }
                    catch(error:ErrnoException) { if(!retry(error)) throw error }
                }
                offset+=size
            }
        }
    }
}
