package com.w2w.app.controller

import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.opengl.Matrix
import android.os.Handler
import android.view.Surface
import com.w2w.app.log.AppLogger
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.ViewportTransform
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.FloatBuffer

/**
 * Zero-CPU-copy GLES 2.0 `SurfaceTexture -> EGLSurface` video renderer.
 *
 * `MediaCodec` decodes directly into an external OES GPU texture ([decoderInputSurface]);
 * a minimal GLES 2.0 quad draws it onto the viewer's `SurfaceView` `EGLSurface` honoring
 * `(displayMode, zoom, panX, panY)` at full native 120/165/240 Hz without Compose
 * `graphicsLayer` clipping artifacts on raw `SurfaceView`s.
 *
 * Single-threaded ownership: ALL methods must be called on `VideoDecoderRenderer`'s
 * dedicated decoder `HandlerThread`.
 */
internal class GlVideoSurfaceRenderer {

    private var eglDisplay: EGLDisplay = EGL14.EGL_NO_DISPLAY
    private var eglContext: EGLContext = EGL14.EGL_NO_CONTEXT
    private var eglSurface: EGLSurface = EGL14.EGL_NO_SURFACE

    private var programId: Int = 0
    private var oesTextureId: Int = 0
    private var aPositionLoc: Int = -1
    private var aTexCoordLoc: Int = -1
    private var uTexMatrixLoc: Int = -1
    private var uSamplerLoc: Int = -1

    private var surfaceTexture: SurfaceTexture? = null
    private var decoderInputSurface: Surface? = null

    private var surfaceWidth: Int = 0
    private var surfaceHeight: Int = 0
    private var videoWidth: Int = 0
    private var videoHeight: Int = 0
    private var displayMode: DisplayMode = DisplayMode.FIT
    private var zoom: Float = 1f
    private var panX: Float = 0f
    private var panY: Float = 0f
    private var hasFrame: Boolean = false

    private val stMatrix = FloatArray(16).apply { Matrix.setIdentityM(this, 0) }
    private val quadPositions = FloatArray(8)
    private val positionBuffer: FloatBuffer = ByteBuffer
        .allocateDirect(8 * 4)
        .order(ByteOrder.nativeOrder())
        .asFloatBuffer()
    private val texCoordBuffer: FloatBuffer = ByteBuffer
        .allocateDirect(8 * 4)
        .order(ByteOrder.nativeOrder())
        .asFloatBuffer()
        .apply {
            // Standard GLES TRIANGLE_STRIP UVs paired with SurfaceTexture.getTransformMatrix()
            put(
                floatArrayOf(
                    0f, 0f, // bottom-left
                    1f, 0f, // bottom-right
                    0f, 1f, // top-left
                    1f, 1f  // top-right
                )
            )
            position(0)
        }

    val isReady: Boolean
        get() = eglSurface != EGL14.EGL_NO_SURFACE && decoderInputSurface?.isValid == true

    /**
     * Initializes EGL + GLES 2.0 + external OES [SurfaceTexture] bound to [displaySurface].
     * Returns the decoder input [Surface] on success, or `null` if EGL/GLES initialization fails
     * (caller should fall back seamlessly to direct [displaySurface] decoding).
     */
    fun initialize(
        displaySurface: Surface,
        width: Int,
        height: Int,
        callbackHandler: Handler
    ): Surface? {
        release()
        if (!displaySurface.isValid) return null

        val ok = runCatching {
            val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
            if (display == EGL14.EGL_NO_DISPLAY) {
                throw IllegalStateException("eglGetDisplay failed")
            }
            eglDisplay = display

            val version = IntArray(2)
            if (!EGL14.eglInitialize(display, version, 0, version, 1)) {
                throw IllegalStateException("eglInitialize failed (err=0x${Integer.toHexString(EGL14.eglGetError())})")
            }

            val configAttribs = intArrayOf(
                EGL14.EGL_RED_SIZE, 8,
                EGL14.EGL_GREEN_SIZE, 8,
                EGL14.EGL_BLUE_SIZE, 8,
                EGL14.EGL_ALPHA_SIZE, 8,
                EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT,
                EGL14.EGL_NONE
            )
            val configs = arrayOfNulls<EGLConfig>(1)
            val numConfigs = IntArray(1)
            if (!EGL14.eglChooseConfig(display, configAttribs, 0, configs, 0, 1, numConfigs, 0) ||
                numConfigs[0] <= 0 || configs[0] == null
            ) {
                throw IllegalStateException("eglChooseConfig failed")
            }
            val config = configs[0]!!

            val ctxAttribs = intArrayOf(
                EGL14.EGL_CONTEXT_CLIENT_VERSION, 2,
                EGL14.EGL_NONE
            )
            val context = EGL14.eglCreateContext(display, config, EGL14.EGL_NO_CONTEXT, ctxAttribs, 0)
            if (context == null || context == EGL14.EGL_NO_CONTEXT) {
                throw IllegalStateException("eglCreateContext failed")
            }
            eglContext = context

            val surfaceAttribs = intArrayOf(EGL14.EGL_NONE)
            val windowSurface = EGL14.eglCreateWindowSurface(display, config, displaySurface, surfaceAttribs, 0)
            if (windowSurface == null || windowSurface == EGL14.EGL_NO_SURFACE) {
                throw IllegalStateException("eglCreateWindowSurface failed")
            }
            eglSurface = windowSurface

            if (!EGL14.eglMakeCurrent(display, windowSurface, windowSurface, context)) {
                throw IllegalStateException("eglMakeCurrent failed")
            }

            val queriedW = queryEglSurfaceDim(EGL14.EGL_WIDTH)
            val queriedH = queryEglSurfaceDim(EGL14.EGL_HEIGHT)
            surfaceWidth = if (width > 0) width else queriedW.coerceAtLeast(1)
            surfaceHeight = if (height > 0) height else queriedH.coerceAtLeast(1)

            setupGlPipeline()

            val st = SurfaceTexture(oesTextureId)
            st.setOnFrameAvailableListener({ onFrameAvailable() }, callbackHandler)
            surfaceTexture = st
            decoderInputSurface = Surface(st)
            hasFrame = false

            // Clear surface immediately to pure black so no stale GPU garbage flashes
            GLES20.glViewport(0, 0, surfaceWidth, surfaceHeight)
            GLES20.glClearColor(0f, 0f, 0f, 1f)
            GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)
            EGL14.eglSwapBuffers(display, windowSurface)
            true
        }.onFailure { err ->
            AppLogger.w("GlVideoRenderer", "EGL/GLES init failed (${err.message}); falling back to direct SurfaceView")
            release()
        }.getOrDefault(false)

        return if (ok) decoderInputSurface else null
    }

    fun updateSurfaceSize(width: Int, height: Int) {
        if (!isReady) return
        val w = if (width > 0) width else queryEglSurfaceDim(EGL14.EGL_WIDTH)
        val h = if (height > 0) height else queryEglSurfaceDim(EGL14.EGL_HEIGHT)
        if (w <= 0 || h <= 0) return
        if (w == surfaceWidth && h == surfaceHeight) return
        surfaceWidth = w
        surfaceHeight = h
        if (hasFrame) {
            drawCurrentTexture()
        }
    }

    fun updateVideoSize(width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        if (videoWidth == width && videoHeight == height) return
        videoWidth = width
        videoHeight = height
        if (isReady && hasFrame) {
            drawCurrentTexture()
        }
    }

    fun updateTransform(mode: DisplayMode, zoom: Float, panX: Float, panY: Float) {
        val clampedZoom = zoom.coerceIn(ViewportTransform.MIN_ZOOM, ViewportTransform.MAX_ZOOM)
        if (displayMode == mode &&
            this.zoom == clampedZoom &&
            this.panX == panX &&
            this.panY == panY
        ) {
            return
        }
        displayMode = mode
        this.zoom = clampedZoom
        this.panX = panX
        this.panY = panY
        if (isReady && hasFrame) {
            drawCurrentTexture()
        }
    }

    private fun onFrameAvailable() {
        val st = surfaceTexture ?: return
        if (!isReady) return
        runCatching {
            ensureCurrent()
            st.updateTexImage()
            st.getTransformMatrix(stMatrix)
            hasFrame = true
            drawCurrentTexture()
        }.onFailure { err ->
            AppLogger.w("GlVideoRenderer", "onFrameAvailable draw error: ${err.message}")
        }
    }

    private fun drawCurrentTexture() {
        if (!isReady || !hasFrame) return
        ensureCurrent()

        val sw = surfaceWidth.coerceAtLeast(1)
        val sh = surfaceHeight.coerceAtLeast(1)
        val vw = if (videoWidth > 0) videoWidth else sw
        val vh = if (videoHeight > 0) videoHeight else sh

        val vp = ViewportTransform.compute(
            containerWidth = sw.toFloat(),
            containerHeight = sh.toFloat(),
            videoWidth = vw.toFloat(),
            videoHeight = vh.toFloat(),
            mode = displayMode,
            zoom = zoom,
            panX = panX,
            panY = panY
        )

        val ndcLeft = (vp.contentLeft / sw.toFloat()) * 2f - 1f
        val ndcRight = (vp.contentRight / sw.toFloat()) * 2f - 1f
        val ndcTop = 1f - (vp.contentTop / sh.toFloat()) * 2f
        val ndcBottom = 1f - (vp.contentBottom / sh.toFloat()) * 2f

        quadPositions[0] = ndcLeft
        quadPositions[1] = ndcBottom
        quadPositions[2] = ndcRight
        quadPositions[3] = ndcBottom
        quadPositions[4] = ndcLeft
        quadPositions[5] = ndcTop
        quadPositions[6] = ndcRight
        quadPositions[7] = ndcTop

        positionBuffer.position(0)
        positionBuffer.put(quadPositions)
        positionBuffer.position(0)

        GLES20.glViewport(0, 0, sw, sh)
        GLES20.glClearColor(0f, 0f, 0f, 1f)
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT)

        GLES20.glUseProgram(programId)
        GLES20.glActiveTexture(GLES20.GL_TEXTURE0)
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, oesTextureId)
        GLES20.glUniform1i(uSamplerLoc, 0)
        GLES20.glUniformMatrix4fv(uTexMatrixLoc, 1, false, stMatrix, 0)

        GLES20.glEnableVertexAttribArray(aPositionLoc)
        GLES20.glVertexAttribPointer(aPositionLoc, 2, GLES20.GL_FLOAT, false, 0, positionBuffer)

        GLES20.glEnableVertexAttribArray(aTexCoordLoc)
        GLES20.glVertexAttribPointer(aTexCoordLoc, 2, GLES20.GL_FLOAT, false, 0, texCoordBuffer)

        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)

        GLES20.glDisableVertexAttribArray(aPositionLoc)
        GLES20.glDisableVertexAttribArray(aTexCoordLoc)
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, 0)

        EGL14.eglSwapBuffers(eglDisplay, eglSurface)
    }

    private fun ensureCurrent() {
        if (EGL14.eglGetCurrentContext() != eglContext ||
            EGL14.eglGetCurrentSurface(EGL14.EGL_DRAW) != eglSurface
        ) {
            EGL14.eglMakeCurrent(eglDisplay, eglSurface, eglSurface, eglContext)
        }
    }

    private fun queryEglSurfaceDim(attrib: Int): Int {
        if (eglDisplay == EGL14.EGL_NO_DISPLAY || eglSurface == EGL14.EGL_NO_SURFACE) return 0
        val out = IntArray(1)
        return if (EGL14.eglQuerySurface(eglDisplay, eglSurface, attrib, out, 0)) out[0] else 0
    }

    private fun setupGlPipeline() {
        val vs = compileShader(GLES20.GL_VERTEX_SHADER, VERTEX_SHADER)
        val fs = compileShader(GLES20.GL_FRAGMENT_SHADER, FRAGMENT_SHADER)
        val program = GLES20.glCreateProgram()
        GLES20.glAttachShader(program, vs)
        GLES20.glAttachShader(program, fs)
        GLES20.glLinkProgram(program)
        val linkStatus = IntArray(1)
        GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, linkStatus, 0)
        GLES20.glDeleteShader(vs)
        GLES20.glDeleteShader(fs)
        if (linkStatus[0] == 0) {
            val info = GLES20.glGetProgramInfoLog(program)
            GLES20.glDeleteProgram(program)
            throw IllegalStateException("GL program link failed: $info")
        }
        programId = program
        aPositionLoc = GLES20.glGetAttribLocation(program, "aPosition")
        aTexCoordLoc = GLES20.glGetAttribLocation(program, "aTexCoord")
        uTexMatrixLoc = GLES20.glGetUniformLocation(program, "uTexMatrix")
        uSamplerLoc = GLES20.glGetUniformLocation(program, "sTexture")

        val textures = IntArray(1)
        GLES20.glGenTextures(1, textures, 0)
        oesTextureId = textures[0]
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, oesTextureId)
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR)
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR)
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_CLAMP_TO_EDGE)
        GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, GLES20.GL_TEXTURE_WRAP_T, GLES20.GL_CLAMP_TO_EDGE)
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, 0)
    }

    private fun compileShader(type: Int, source: String): Int {
        val shader = GLES20.glCreateShader(type)
        GLES20.glShaderSource(shader, source)
        GLES20.glCompileShader(shader)
        val compiled = IntArray(1)
        GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, compiled, 0)
        if (compiled[0] == 0) {
            val info = GLES20.glGetShaderInfoLog(shader)
            GLES20.glDeleteShader(shader)
            throw IllegalStateException("GL shader compile failed: $info")
        }
        return shader
    }

    fun release() {
        hasFrame = false
        runCatching { surfaceTexture?.setOnFrameAvailableListener(null) }
        runCatching { decoderInputSurface?.release() }
        decoderInputSurface = null
        runCatching { surfaceTexture?.release() }
        surfaceTexture = null

        if (eglDisplay != EGL14.EGL_NO_DISPLAY) {
            runCatching {
                if (eglContext != EGL14.EGL_NO_CONTEXT && eglSurface != EGL14.EGL_NO_SURFACE) {
                    EGL14.eglMakeCurrent(eglDisplay, eglSurface, eglSurface, eglContext)
                }
                if (oesTextureId != 0) {
                    GLES20.glDeleteTextures(1, intArrayOf(oesTextureId), 0)
                    oesTextureId = 0
                }
                if (programId != 0) {
                    GLES20.glDeleteProgram(programId)
                    programId = 0
                }
                EGL14.eglMakeCurrent(
                    eglDisplay,
                    EGL14.EGL_NO_SURFACE,
                    EGL14.EGL_NO_SURFACE,
                    EGL14.EGL_NO_CONTEXT
                )
                if (eglSurface != EGL14.EGL_NO_SURFACE) {
                    EGL14.eglDestroySurface(eglDisplay, eglSurface)
                }
                if (eglContext != EGL14.EGL_NO_CONTEXT) {
                    EGL14.eglDestroyContext(eglDisplay, eglContext)
                }
                EGL14.eglTerminate(eglDisplay)
            }
        }
        eglSurface = EGL14.EGL_NO_SURFACE
        eglContext = EGL14.EGL_NO_CONTEXT
        eglDisplay = EGL14.EGL_NO_DISPLAY
        surfaceWidth = 0
        surfaceHeight = 0
    }

    companion object {
        private const val VERTEX_SHADER = """
            attribute vec2 aPosition;
            attribute vec2 aTexCoord;
            uniform mat4 uTexMatrix;
            varying vec2 vTexCoord;
            void main() {
                gl_Position = vec4(aPosition, 0.0, 1.0);
                vTexCoord = (uTexMatrix * vec4(aTexCoord, 0.0, 1.0)).xy;
            }
        """

        private const val FRAGMENT_SHADER = """
            #extension GL_OES_EGL_image_external : require
            precision mediump float;
            uniform samplerExternalOES sTexture;
            varying vec2 vTexCoord;
            void main() {
                gl_FragColor = texture2D(sTexture, vTexCoord);
            }
        """
    }
}
