package com.phonevr.client

import android.opengl.GLSurfaceView
import android.os.Build
import android.os.Bundle
import android.view.Surface
import android.view.WindowManager
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.util.concurrent.atomic.AtomicBoolean

class MainActivity : AppCompatActivity() {

    private var glView: GLSurfaceView? = null
    private var imuTracker: ImuTracker? = null
    private var decoder: LowLatencyDecoder? = null
    private var controlSocket: DatagramSocket? = null
    private var videoSocket: DatagramSocket? = null
    private val running = AtomicBoolean(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)

        val inputHost = findViewById<EditText>(R.id.inputHost)
        val checkHevc = findViewById<CheckBox>(R.id.checkHevc)
        val check120Hz = findViewById<CheckBox>(R.id.check120Hz)
        val btnConnect = findViewById<Button>(R.id.btnConnect)

        btnConnect.setOnClickListener {
            val host = inputHost.text.toString().trim()
            val hevc = checkHevc.isChecked
            val hz = if (check120Hz.isChecked) 120 else 90
            enterVrMode(host, hevc, hz)
        }
    }

    private fun enterVrMode(host: String, useHevc: Boolean, refreshHz: Int) {
        if (host.isEmpty() || running.getAndSet(true)) return
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            window.setSustainedPerformanceMode(true)
        }

        val insetsController = WindowCompat.getInsetsController(window, window.decorView)
        insetsController.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        insetsController.hide(WindowInsetsCompat.Type.systemBars())

        val width = 2880
        val height = 1440

        val ctrlSock = DatagramSocket()
        val vidSock = DatagramSocket(Protocol.DEFAULT_VIDEO_PORT).apply {
            receiveBufferSize = 4 * 1024 * 1024
        }
        controlSocket = ctrlSock
        videoSocket = vidSock

        Thread {
            val addr = try {
                InetAddress.getByName(host)
            } catch (_: Exception) {
                running.set(false)
                return@Thread
            }
            val tracker = ImuTracker(this, addr, Protocol.DEFAULT_CONTROL_PORT, ctrlSock)
            imuTracker = tracker
            tracker.start()

            // Send ClientConfig handshake
            val cfg = Protocol.encodeClientConfig(
                width = width,
                height = height,
                refreshHz = refreshHz,
                ipdMm = 63.0f,
                hevc = useHevc,
                bitrateKbps = 60_000,
                videoPort = Protocol.DEFAULT_VIDEO_PORT
            )
            ctrlSock.send(DatagramPacket(cfg, cfg.size, addr, Protocol.DEFAULT_CONTROL_PORT))

            runOnUiThread {
                lateinit var renderer: VrRenderer
                renderer = VrRenderer(tracker) { surface: Surface ->
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        surface.setFrameRate(
                            refreshHz.toFloat(),
                            Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
                        )
                    }
                    decoder = LowLatencyDecoder(width, height, useHevc, surface).apply {
                        start()
                    }
                    startVideoReceiveLoop(vidSock, renderer)
                }

                glView = GLSurfaceView(this).apply {
                    setEGLContextClientVersion(3)
                    setRenderer(renderer)
                    renderMode = GLSurfaceView.RENDERMODE_CONTINUOUSLY
                }
                setContentView(glView)
            }
        }.start()
    }

    private fun startVideoReceiveLoop(vidSock: DatagramSocket, renderer: VrRenderer) {
        Thread {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY)
            val rxBuf = ByteArray(2048)
            val pkt = DatagramPacket(rxBuf, rxBuf.size)
            val reassembler = FrameReassembler()

            while (running.get()) {
                try {
                    vidSock.receive(pkt)
                    val hdr = Protocol.decodeVideoChunkHeader(rxBuf, pkt.length) ?: continue
                    val frame = reassembler.pushChunk(hdr, rxBuf) ?: continue
                    renderer.lastFramePoseSeq = frame.poseSeq
                    val isIdr = (frame.flags and Protocol.FLAG_IDR) != 0
                    decoder?.submitFrame(frame.data, frame.timestampNs / 1000L, isIdr)
                } catch (_: Exception) {
                    if (!running.get()) break
                }
            }
        }.start()
    }

    override fun onPause() {
        glView?.onPause()
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        glView?.onResume()
    }

    override fun onDestroy() {
        running.set(false)
        imuTracker?.stop()
        decoder?.release()
        controlSocket?.close()
        videoSocket?.close()
        super.onDestroy()
    }
}
