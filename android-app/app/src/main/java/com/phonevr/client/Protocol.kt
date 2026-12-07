package com.phonevr.client

import java.nio.ByteBuffer
import java.nio.ByteOrder

object Protocol {
    val MAGIC = byteArrayOf('P'.code.toByte(), 'V'.code.toByte(), 'R'.code.toByte(), '1'.code.toByte())
    const val DEFAULT_VIDEO_PORT = 9943
    const val DEFAULT_CONTROL_PORT = 9944

    const val PKT_IMU_POSE: Byte = 0x01
    const val PKT_CLIENT_CONFIG: Byte = 0x02
    const val PKT_TIMING_FEEDBACK: Byte = 0x03
    const val PKT_REQUEST_IDR: Byte = 0x04
    const val PKT_VIDEO_CHUNK: Byte = 0x10

    const val FLAG_IDR = 0x01
    const val FLAG_HEVC = 0x02

    const val VIDEO_CHUNK_HEADER_SIZE = 29

    fun encodeImuPose(
        out: ByteArray,
        seq: Int,
        timestampNs: Long,
        quat: FloatArray,
        angVel: FloatArray,
        accel: FloatArray
    ): Int {
        val bb = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)
        bb.put(MAGIC)
        bb.put(PKT_IMU_POSE)
        bb.putInt(seq)
        bb.putLong(timestampNs)
        for (i in 0..3) bb.putFloat(quat[i])
        for (i in 0..2) bb.putFloat(angVel[i])
        for (i in 0..2) bb.putFloat(accel[i])
        return 57
    }

    fun encodeClientConfig(
        width: Int,
        height: Int,
        refreshHz: Int,
        ipdMm: Float,
        hevc: Boolean,
        bitrateKbps: Int,
        videoPort: Int
    ): ByteArray {
        val out = ByteArray(22)
        val bb = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)
        bb.put(MAGIC)
        bb.put(PKT_CLIENT_CONFIG)
        bb.putShort(width.toShort())
        bb.putShort(height.toShort())
        bb.putShort(refreshHz.toShort())
        bb.putFloat(ipdMm)
        bb.put(if (hevc) 1.toByte() else 0.toByte())
        bb.putInt(bitrateKbps)
        bb.putShort(videoPort.toShort())
        return out
    }

    fun encodeTimingFeedback(
        lastFrameId: Int,
        decodeUs: Int,
        renderUs: Int,
        droppedFrames: Int,
        queueDepth: Int
    ): ByteArray {
        val out = ByteArray(20)
        val bb = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)
        bb.put(MAGIC)
        bb.put(PKT_TIMING_FEEDBACK)
        bb.putInt(lastFrameId)
        bb.putInt(decodeUs)
        bb.putInt(renderUs)
        bb.putShort(droppedFrames.toShort())
        bb.put(queueDepth.toByte())
        return out
    }

    data class VideoChunk(
        val frameId: Int,
        val chunkIdx: Int,
        val totalChunks: Int,
        val flags: Int,
        val poseSeq: Int,
        val timestampNs: Long,
        val payloadLen: Int
    )

    fun decodeVideoChunkHeader(data: ByteArray, length: Int): VideoChunk? {
        if (length < VIDEO_CHUNK_HEADER_SIZE) return null
        if (data[0] != MAGIC[0] || data[1] != MAGIC[1] || data[2] != MAGIC[2] || data[3] != MAGIC[3]) {
            return null
        }
        if (data[4] != PKT_VIDEO_CHUNK) return null

        val bb = ByteBuffer.wrap(data, 5, VIDEO_CHUNK_HEADER_SIZE - 5).order(ByteOrder.LITTLE_ENDIAN)
        val frameId = bb.int
        val chunkIdx = bb.short.toInt() and 0xFFFF
        val totalChunks = bb.short.toInt() and 0xFFFF
        val flags = bb.get().toInt() and 0xFF
        val poseSeq = bb.int
        val timestampNs = bb.long
        val payloadLen = bb.short.toInt() and 0xFFFF
        if (VIDEO_CHUNK_HEADER_SIZE + payloadLen > length || totalChunks == 0 || chunkIdx >= totalChunks) {
            return null
        }
        return VideoChunk(frameId, chunkIdx, totalChunks, flags, poseSeq, timestampNs, payloadLen)
    }
}

/**
 * Lock-free-style single-frame reassembler that immediately discards stale partial frames
 * instead of stalling on missing UDP packets.
 */
class FrameReassembler {
    private var currentFrameId = -1
    private var totalChunks = 0
    private var receivedMask: BooleanArray = BooleanArray(0)
    private var receivedCount = 0
    private var chunks: Array<ByteArray?> = emptyArray()
    private var currentFlags = 0
    private var currentPoseSeq = 0
    private var currentTimestampNs = 0L

    data class AssembledFrame(
        val frameId: Int,
        val flags: Int,
        val poseSeq: Int,
        val timestampNs: Long,
        val data: ByteArray
    )

    fun pushChunk(hdr: Protocol.VideoChunk, packet: ByteArray): AssembledFrame? {
        if (hdr.frameId != currentFrameId) {
            // New frame started; drop any incomplete older frame to avoid latency buildup
            currentFrameId = hdr.frameId
            totalChunks = hdr.totalChunks
            receivedMask = BooleanArray(totalChunks)
            chunks = arrayOfNulls(totalChunks)
            receivedCount = 0
            currentFlags = hdr.flags
            currentPoseSeq = hdr.poseSeq
            currentTimestampNs = hdr.timestampNs
        }

        if (hdr.chunkIdx >= totalChunks || receivedMask[hdr.chunkIdx]) {
            return null
        }

        val slice = packet.copyOfRange(
            Protocol.VIDEO_CHUNK_HEADER_SIZE,
            Protocol.VIDEO_CHUNK_HEADER_SIZE + hdr.payloadLen
        )
        chunks[hdr.chunkIdx] = slice
        receivedMask[hdr.chunkIdx] = true
        receivedCount++

        if (receivedCount == totalChunks) {
            var totalSize = 0
            for (c in chunks) totalSize += c?.size ?: 0
            val assembled = ByteArray(totalSize)
            var offset = 0
            for (c in chunks) {
                if (c != null) {
                    System.arraycopy(c, 0, assembled, offset, c.size)
                    offset += c.size
                }
            }
            currentFrameId = -1
            return AssembledFrame(hdr.frameId, currentFlags, currentPoseSeq, currentTimestampNs, assembled)
        }
        return null
    }
}
