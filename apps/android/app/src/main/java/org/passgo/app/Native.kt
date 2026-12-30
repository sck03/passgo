package org.passgo.app

import androidx.annotation.Keep

@Keep
object Native {
    init { System.loadLibrary("passgo_android") }
    external fun lifecycleBegin(): Long
    external fun lifecycleRecord(attempt: Long, event: Int, osCode: Int): Int
    external fun lifecycleDiagnostics(): ByteArray
    external fun start(attempt: Long, path: String, secrets: ByteArray): Long
    external fun stop(handle: Long): Int
    external fun inputBatch(handle: Long, packets: ByteArray, length: Int): Int
    external fun outputBatch(handle: Long, buffer: ByteArray): Int
    external fun settings(handle: Long): ByteArray
    external fun command(handle: Long, request: ByteArray): ByteArray
    external fun controlKind(name: ByteArray): Int
    external fun protocolCatalog(): ByteArray
    external fun validateControl(request: ByteArray, reply: ByteArray): ByteArray
    external fun networkChanged(handle: Long): Int
    external fun memoryPressure(handle: Long, level: Int): Int
    external fun profile(path: ByteArray, request: ByteArray): ByteArray
    external fun importProfile(path: ByteArray, data: ByteArray, revision: ByteArray, candidate: ByteArray): ByteArray
    external fun fetchProfile(url: ByteArray): ByteArray
    external fun decodeQr(data: ByteArray, width: Int, height: Int): ByteArray
}
