package com.phonevr.client

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.view.Surface

/**
 * Hardware zero-copy MediaCodec decoder configured for ultra-low-latency VR streaming.
 */
class LowLatencyDecoder(
    private val width: Int,
    private val height: Int,
    private val isHevc: Boolean,
    private val outputSurface: Surface
) {
    private var codec: MediaCodec? = null
    private val bufferInfo = MediaCodec.BufferInfo()

    fun start() {
        val mime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val format = MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0) // Realtime priority
            setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
        }
        codec = MediaCodec.createDecoderByType(mime).apply {
            configure(format, outputSurface, null, 0)
            start()
        }
    }

    @Synchronized
    fun submitFrame(data: ByteArray, timestampUs: Long, isConfigOrIdr: Boolean) {
        val c = codec ?: return
        val inIdx = try {
            c.dequeueInputBuffer(2_000)
        } catch (_: Exception) {
            return
        }
        if (inIdx >= 0) {
            val buf = c.getInputBuffer(inIdx) ?: return
            buf.clear()
            if (data.size <= buf.capacity()) {
                buf.put(data)
                val flags = if (isConfigOrIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                c.queueInputBuffer(inIdx, 0, data.size, timestampUs, flags)
            } else {
                c.queueInputBuffer(inIdx, 0, 0, timestampUs, 0)
            }
        }
        drainOutputs()
    }

    fun drainOutputs(): Boolean {
        val c = codec ?: return false
        var rendered = false
        while (true) {
            val outIdx = try {
                c.dequeueOutputBuffer(bufferInfo, 0)
            } catch (_: Exception) {
                break
            }
            if (outIdx >= 0) {
                c.releaseOutputBuffer(outIdx, true)
                rendered = true
            } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED ||
                       outIdx == MediaCodec.INFO_OUTPUT_BUFFERS_CHANGED) {
                continue
            } else {
                break
            }
        }
        return rendered
    }

    @Synchronized
    fun release() {
        try {
            codec?.stop()
            codec?.release()
        } catch (_: Exception) {
        }
        codec = null
    }
}
