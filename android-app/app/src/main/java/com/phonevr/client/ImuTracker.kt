package com.phonevr.client

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.Handler
import android.os.HandlerThread
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.sqrt

/**
 * High-rate (400-1000 Hz) IMU sensor tracker that streams orientation & angular velocity
 * to the PC and maintains a pose history ring buffer for phone-side Asynchronous Timewarp (ATW).
 */
class ImuTracker(
    context: Context,
    private val hostAddress: InetAddress,
    private val controlPort: Int,
    private val socket: DatagramSocket
) : SensorEventListener {

    private val sensorManager = context.getSystemService(Context.SENSOR_SERVICE) as SensorManager
    private val rotSensor: Sensor? =
        sensorManager.getDefaultSensor(Sensor.TYPE_GAME_ROTATION_VECTOR)
            ?: sensorManager.getDefaultSensor(Sensor.TYPE_ROTATION_VECTOR)
    private val gyroSensor: Sensor? = sensorManager.getDefaultSensor(Sensor.TYPE_GYROSCOPE)
    private val accelSensor: Sensor? = sensorManager.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)

    private val seqCounter = AtomicInteger(1)
    private val txBuf = ByteArray(64)

    @Volatile private var latestQuat = floatArrayOf(0f, 0f, 0f, 1f)
    @Volatile private var latestGyro = floatArrayOf(0f, 0f, 0f)
    @Volatile private var latestAccel = floatArrayOf(0f, 0f, 0f)

    // Ring buffer of recent poses for ATW lookup by pose_seq
    private val ringSize = 256
    private val poseHistory = Array(ringSize) { floatArrayOf(0f, 0f, 0f, 1f) }
    private val poseSeqs = IntArray(ringSize)

    private val rotMatrix = FloatArray(9)
    private val remappedMatrix = FloatArray(9)

    private var sensorThread: HandlerThread? = null

    fun start() {
        val ht = HandlerThread("PhoneVR_IMU").apply { start() }
        sensorThread = ht
        val handler = Handler(ht.looper)
        rotSensor?.let { sensorManager.registerListener(this, it, SensorManager.SENSOR_DELAY_FASTEST, handler) }
        gyroSensor?.let { sensorManager.registerListener(this, it, SensorManager.SENSOR_DELAY_FASTEST, handler) }
        accelSensor?.let { sensorManager.registerListener(this, it, SensorManager.SENSOR_DELAY_FASTEST, handler) }
    }

    fun stop() {
        sensorManager.unregisterListener(this)
        sensorThread?.quitSafely()
        sensorThread = null
    }

    @Synchronized
    fun getCurrentQuat(): FloatArray = latestQuat.copyOf()

    @Synchronized
    fun getPoseForSeq(seq: Int): FloatArray {
        if (seq == 0) return latestQuat.copyOf()
        val idx = (seq and (ringSize - 1))
        return if (poseSeqs[idx] == seq) poseHistory[idx].copyOf() else latestQuat.copyOf()
    }

    override fun onSensorChanged(event: SensorEvent) {
        when (event.sensor.type) {
            Sensor.TYPE_GYROSCOPE -> {
                // Landscape (ROTATION_90) -> OpenVR (+X right, +Y up, -Z forward)
                latestGyro = floatArrayOf(-event.values[1], event.values[0], event.values[2])
            }
            Sensor.TYPE_ACCELEROMETER -> {
                latestAccel = floatArrayOf(-event.values[1], event.values[0], event.values[2])
            }
            Sensor.TYPE_GAME_ROTATION_VECTOR, Sensor.TYPE_ROTATION_VECTOR -> {
                SensorManager.getRotationMatrixFromVector(rotMatrix, event.values)
                SensorManager.remapCoordinateSystem(
                    rotMatrix,
                    SensorManager.AXIS_MINUS_Y,
                    SensorManager.AXIS_X,
                    remappedMatrix
                )
                val qDev = matrixToQuaternion(remappedMatrix)
                // Rotate Android Z-up world into OpenVR Y-up world: Rx(-90 deg) * qDev
                val s = 0.70710677f
                val q = quatMul(floatArrayOf(-s, 0f, 0f, s), qDev)

                var seq: Int
                synchronized(this) {
                    latestQuat = q
                    seq = seqCounter.getAndIncrement()
                    if (seq == 0) seq = seqCounter.getAndIncrement()
                    val idx = seq and (ringSize - 1)
                    poseSeqs[idx] = seq
                    poseHistory[idx] = q
                }

                val len = Protocol.encodeImuPose(
                    txBuf,
                    seq,
                    event.timestamp,
                    q,
                    latestGyro,
                    latestAccel
                )
                try {
                    socket.send(DatagramPacket(txBuf, len, hostAddress, controlPort))
                } catch (_: Exception) {
                }
            }
        }
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}

    private fun matrixToQuaternion(m: FloatArray): FloatArray {
        val trace = m[0] + m[4] + m[8]
        val x: Float
        val y: Float
        val z: Float
        val w: Float
        if (trace > 0f) {
            val s = 0.5f / sqrt(trace + 1.0f)
            w = 0.25f / s
            x = (m[7] - m[5]) * s
            y = (m[2] - m[6]) * s
            z = (m[3] - m[1]) * s
        } else if (m[0] > m[4] && m[0] > m[8]) {
            val s = 2.0f * sqrt(1.0f + m[0] - m[4] - m[8])
            w = (m[7] - m[5]) / s
            x = 0.25f * s
            y = (m[1] + m[3]) / s
            z = (m[2] + m[6]) / s
        } else if (m[4] > m[8]) {
            val s = 2.0f * sqrt(1.0f + m[4] - m[0] - m[8])
            w = (m[2] - m[6]) / s
            x = (m[1] + m[3]) / s
            y = 0.25f * s
            z = (m[5] + m[7]) / s
        } else {
            val s = 2.0f * sqrt(1.0f + m[8] - m[0] - m[4])
            w = (m[3] - m[1]) / s
            x = (m[2] + m[6]) / s
            y = (m[5] + m[7]) / s
            z = 0.25f * s
        }
        return floatArrayOf(x, y, z, w)
    }

    private fun quatMul(a: FloatArray, b: FloatArray): FloatArray = floatArrayOf(
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2]
    )
}
