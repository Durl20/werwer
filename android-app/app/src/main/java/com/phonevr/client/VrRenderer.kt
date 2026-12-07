package com.phonevr.client

import android.graphics.SurfaceTexture
import android.opengl.GLES11Ext
import android.opengl.GLES30
import android.opengl.GLSurfaceView
import android.view.Surface
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.FloatBuffer
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10

/**
 * VSync-locked OpenGL ES 3.0 VR Renderer with:
 * - Zero-copy SurfaceTexture (OES) video sampling
 * - Asynchronous Timewarp (ATW) rotational reprojection to eliminate micro-freezes
 * - Brown-Conrady barrel distortion + RGB chromatic aberration correction
 */
class VrRenderer(
    private val imuTracker: ImuTracker,
    private val onSurfaceReady: (Surface) -> Unit
) : GLSurfaceView.Renderer {

    private var programId = 0
    private var oesTextureId = 0
    private var surfaceTexture: SurfaceTexture? = null
    private var outputSurface: Surface? = null

    @Volatile private var frameAvailable = false
    @Volatile var lastFramePoseSeq: Int = 0

    private var uEyeOffsetLoc = 0
    private var uTimewarpOffsetLoc = 0
    private var screenW = 1920
    private var screenH = 1080

    private val quadVertices: FloatBuffer = ByteBuffer
        .allocateDirect(4 * 4 * 4)
        .order(ByteOrder.nativeOrder())
        .asFloatBuffer()
        .apply {
            // x, y, u, v
            put(
                floatArrayOf(
                    -1f, -1f, 0f, 1f,
                     1f, -1f, 1f, 1f,
                    -1f,  1f, 0f, 0f,
                     1f,  1f, 1f, 0f
                )
            )
            position(0)
        }

    override fun onSurfaceCreated(gl: GL10?, config: EGLConfig?) {
        programId = buildProgram(VERTEX_SHADER, FRAGMENT_SHADER)
        uEyeOffsetLoc = GLES30.glGetUniformLocation(programId, "uEyeOffset")
        uTimewarpOffsetLoc = GLES30.glGetUniformLocation(programId, "uTimewarpOffset")

        val tex = IntArray(1)
        GLES30.glGenTextures(1, tex, 0)
        oesTextureId = tex[0]
        GLES30.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, oesTextureId)
        GLES30.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES30.GL_TEXTURE_MIN_FILTER, GLES30.GL_LINEAR)
        GLES30.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES30.GL_TEXTURE_MAG_FILTER, GLES30.GL_LINEAR)
        GLES30.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES30.GL_TEXTURE_WRAP_S, GLES30.GL_CLAMP_TO_EDGE)
        GLES30.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES30.GL_TEXTURE_WRAP_T, GLES30.GL_CLAMP_TO_EDGE)

        surfaceTexture = SurfaceTexture(oesTextureId).apply {
            setOnFrameAvailableListener { frameAvailable = true }
        }
        outputSurface = Surface(surfaceTexture).also(onSurfaceReady)
    }

    override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
        screenW = width
        screenH = height
    }

    override fun onDrawFrame(gl: GL10?) {
        if (frameAvailable) {
            frameAvailable = false
            try {
                surfaceTexture?.updateTexImage()
            } catch (_: Exception) {
            }
        }

        // Compute ATW rotational delta between frame's render pose and current vsync IMU pose
        val framePose = imuTracker.getPoseForSeq(lastFramePoseSeq)
        val nowPose = imuTracker.getCurrentQuat()
        val delta = computeDeltaAngles(framePose, nowPose)

        GLES30.glClearColor(0f, 0f, 0f, 1f)
        GLES30.glClear(GLES30.GL_COLOR_BUFFER_BIT)

        GLES30.glUseProgram(programId)
        GLES30.glActiveTexture(GLES30.GL_TEXTURE0)
        GLES30.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, oesTextureId)

        quadVertices.position(0)
        GLES30.glEnableVertexAttribArray(0)
        GLES30.glVertexAttribPointer(0, 2, GLES30.GL_FLOAT, false, 16, quadVertices)

        quadVertices.position(2)
        GLES30.glEnableVertexAttribArray(1)
        GLES30.glVertexAttribPointer(1, 2, GLES30.GL_FLOAT, false, 16, quadVertices)

        GLES30.glUniform2f(uTimewarpOffsetLoc, delta[0], delta[1])

        // Left eye viewport (0..0.5 in SBS texture)
        GLES30.glViewport(0, 0, screenW / 2, screenH)
        GLES30.glUniform1f(uEyeOffsetLoc, 0.0f)
        GLES30.glDrawArrays(GLES30.GL_TRIANGLE_STRIP, 0, 4)

        // Right eye viewport (0.5..1.0 in SBS texture)
        GLES30.glViewport(screenW / 2, 0, screenW / 2, screenH)
        GLES30.glUniform1f(uEyeOffsetLoc, 0.5f)
        GLES30.glDrawArrays(GLES30.GL_TRIANGLE_STRIP, 0, 4)
    }

    private fun computeDeltaAngles(qFrom: FloatArray, qTo: FloatArray): FloatArray {
        // qDelta = conj(qFrom) * qTo (small-angle approximation for UV ATW shift)
        val ix = -qFrom[0]
        val iy = -qFrom[1]
        val iz = -qFrom[2]
        val iw = qFrom[3]

        val dx = iw * qTo[0] + ix * qTo[3] + iy * qTo[2] - iz * qTo[1]
        val dy = iw * qTo[1] - ix * qTo[2] + iy * qTo[3] + iz * qTo[0]
        // Convert small yaw/pitch quaternion components into normalized UV shift
        return floatArrayOf((-dy * 0.45f).coerceIn(-0.08f, 0.08f), (-dx * 0.45f).coerceIn(-0.08f, 0.08f))
    }

    private fun buildProgram(vs: String, fs: String): Int {
        val v = compileShader(GLES30.GL_VERTEX_SHADER, vs)
        val f = compileShader(GLES30.GL_FRAGMENT_SHADER, fs)
        return GLES30.glCreateProgram().also { prog ->
            GLES30.glAttachShader(prog, v)
            GLES30.glAttachShader(prog, f)
            GLES30.glLinkProgram(prog)
        }
    }

    private fun compileShader(type: Int, src: String): Int {
        return GLES30.glCreateShader(type).also { s ->
            GLES30.glShaderSource(s, src)
            GLES30.glCompileShader(s)
        }
    }

    companion object {
        private const val VERTEX_SHADER = """#version 300 es
            layout(location = 0) in vec2 aPos;
            layout(location = 1) in vec2 aUv;
            out vec2 vUv;
            void main() {
                vUv = aUv;
                gl_Position = vec4(aPos, 0.0, 1.0);
            }
        """

        private const val FRAGMENT_SHADER = """#version 300 es
            #extension GL_OES_EGL_image_external_essl3 : require
            precision highp float;
            in vec2 vUv;
            uniform samplerExternalOES uTex;
            uniform float uEyeOffset;
            uniform vec2 uTimewarpOffset;
            out vec4 fragColor;

            vec2 distort(vec2 centered, float k1, float k2, float scale) {
                float r2 = dot(centered, centered);
                float factor = 1.0 + k1 * r2 + k2 * r2 * r2;
                return centered * factor * scale;
            }

            void main() {
                vec2 centered = (vUv - 0.5) * 2.0;
                // Brown-Conrady lens coefficients + RGB chromatic aberration compensation
                vec2 uvR = distort(centered, 0.22, 0.14, 0.88) * 0.5 + 0.5 + uTimewarpOffset;
                vec2 uvG = distort(centered, 0.22, 0.14, 0.89) * 0.5 + 0.5 + uTimewarpOffset;
                vec2 uvB = distort(centered, 0.22, 0.14, 0.90) * 0.5 + 0.5 + uTimewarpOffset;

                if (uvR.x < 0.0 || uvR.x > 1.0 || uvR.y < 0.0 || uvR.y > 1.0 ||
                    uvG.x < 0.0 || uvG.x > 1.0 || uvG.y < 0.0 || uvG.y > 1.0 ||
                    uvB.x < 0.0 || uvB.x > 1.0 || uvB.y < 0.0 || uvB.y > 1.0) {
                    fragColor = vec4(0.0, 0.0, 0.0, 1.0);
                    return;
                }

                float minX = 0.001;
                float maxX = 0.999;
                float r = texture(uTex, vec2(uEyeOffset + clamp(uvR.x, minX, maxX) * 0.5, uvR.y)).r;
                float g = texture(uTex, vec2(uEyeOffset + clamp(uvG.x, minX, maxX) * 0.5, uvG.y)).g;
                float b = texture(uTex, vec2(uEyeOffset + clamp(uvB.x, minX, maxX) * 0.5, uvB.y)).b;
                fragColor = vec4(r, g, b, 1.0);
            }
        """
    }
}
