package com.zeynsoft.zremote

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Surface
import java.util.ArrayDeque

/**
 * Hardware H.264 decoding straight onto a [Surface]. Frames arrive on Rust threads; all
 * codec calls happen on one handler thread so MediaCodec is never used concurrently.
 */
class VideoDecoder {
    private val thread = HandlerThread("video-decoder").apply { start() }
    private val handler = Handler(thread.looper)

    private var surface: Surface? = null
    private var size: Pair<Int, Int>? = null
    private var codec: MediaCodec? = null
    private val pending = ArrayDeque<ByteArray>()
    private val freeInputs = ArrayDeque<Int>()
    /** After a new codec, frames are dropped until a keyframe carries SPS/PPS. */
    private var waitingForKeyframe = true

    fun attach(surface: Surface?) = handler.post {
        this.surface = surface
        restart()
    }

    fun startStream(width: Int, height: Int) = handler.post {
        size = width to height
        restart()
    }

    fun frame(data: ByteArray, keyframe: Boolean) = handler.post {
        if (codec == null) return@post
        if (waitingForKeyframe) {
            if (!keyframe) return@post
            waitingForKeyframe = false
        }
        // Holding more than a few frames only adds delay; start over at the next keyframe.
        if (pending.size > 8) {
            pending.clear()
            waitingForKeyframe = !keyframe
            if (!keyframe) return@post
        }
        pending.add(data)
        feed()
    }

    fun release() = handler.post {
        stopCodec()
        thread.quitSafely()
    }

    private fun restart() {
        stopCodec()
        val s = surface ?: return
        val (w, h) = size ?: return
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
        }
        val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        c.setCallback(object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
                if (codec !== this@VideoDecoder.codec) return
                freeInputs.add(index)
                feed()
            }

            override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                if (codec !== this@VideoDecoder.codec) return
                codec.releaseOutputBuffer(index, true)
            }

            override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
                Log.w(TAG, "decoder error", e)
            }

            override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}
        }, handler)
        c.configure(format, s, null, 0)
        c.start()
        codec = c
        waitingForKeyframe = true
    }

    private fun feed() {
        val c = codec ?: return
        while (pending.isNotEmpty() && freeInputs.isNotEmpty()) {
            val index = freeInputs.poll()!!
            val data = pending.poll()!!
            val buffer = c.getInputBuffer(index) ?: continue
            buffer.clear()
            buffer.put(data)
            c.queueInputBuffer(index, 0, data.size, System.nanoTime() / 1000, 0)
        }
    }

    private fun stopCodec() {
        codec?.let {
            try {
                it.stop()
            } catch (e: IllegalStateException) {
                Log.w(TAG, "stopping decoder", e)
            }
            it.release()
        }
        codec = null
        pending.clear()
        freeInputs.clear()
    }

    private companion object {
        const val TAG = "VideoDecoder"
    }
}
