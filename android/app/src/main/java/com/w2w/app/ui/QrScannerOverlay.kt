package com.w2w.app.ui

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.util.Size as AndroidSize
import android.view.MotionEvent
import android.view.ViewGroup
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.FocusMeteringAction
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.FlashOff
import androidx.compose.material.icons.filled.FlashOn
import androidx.compose.material.icons.filled.PhotoLibrary
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.w2w.app.R
import com.w2w.app.log.AppLogger
import com.w2w.app.qr.QrTools
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

@Composable
fun QrScannerOverlay(
    onQrScanned: (String) -> Unit,
    onDismiss: () -> Unit
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val coroutineScope = rememberCoroutineScope()

    BackHandler(onBack = onDismiss)

    var hasCameraPermission by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
        )
    }
    var cameraPermissionRequested by remember { mutableStateOf(false) }
    var torchEnabled by remember { mutableStateOf(false) }
    var hasFlashUnit by remember { mutableStateOf(false) }
    var boundCamera by remember { mutableStateOf<Camera?>(null) }
    var cameraProvider by remember { mutableStateOf<ProcessCameraProvider?>(null) }
    var statusText by remember { mutableStateOf<String?>(null) }
    var cameraError by remember { mutableStateOf(false) }

    val delivered = remember { AtomicBoolean(false) }
    val isDisposed = remember { AtomicBoolean(false) }
    val analyzerExecutor = remember { Executors.newSingleThreadExecutor() }

    DisposableEffect(Unit) {
        onDispose {
            isDisposed.set(true)
            runCatching { boundCamera?.cameraControl?.enableTorch(false) }
            runCatching { cameraProvider?.unbindAll() }
            cameraProvider = null
            boundCamera = null
            runCatching { analyzerExecutor.shutdownNow() }
        }
    }

    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        hasCameraPermission = granted
        cameraPermissionRequested = true
        AppLogger.i("QrScanner", "Camera permission result: granted=$granted")
    }

    val galleryPickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.GetContent()
    ) { uri: Uri? ->
        if (uri == null) return@rememberLauncherForActivityResult
        coroutineScope.launch {
            val decoded = withContext(Dispatchers.IO) {
                runCatching {
                    val bmp = decodeDownsampledBitmap(context, uri, maxDim = 1600) ?: return@runCatching null
                    try {
                        QrTools.decodeQrFromBitmap(bmp)
                    } finally {
                        if (!bmp.isRecycled) bmp.recycle()
                    }
                }.onFailure { err ->
                    AppLogger.w("QrScanner", "Gallery QR decode failed: ${err.message}")
                }.getOrNull()
            }
            if (!decoded.isNullOrBlank()) {
                if (delivered.compareAndSet(false, true)) {
                    AppLogger.i("QrScanner", "Decoded QR from gallery image (${decoded.length} chars)")
                    onQrScanned(decoded)
                }
            } else {
                statusText = context.getString(R.string.qr_scan_gallery_not_found)
            }
        }
    }

    LaunchedEffect(hasCameraPermission, cameraPermissionRequested) {
        if (!hasCameraPermission && !cameraPermissionRequested) {
            cameraPermissionRequested = true
            cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
        }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black)
    ) {
        if (hasCameraPermission && !cameraError) {
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { viewCtx ->
                    val previewView = PreviewView(viewCtx).apply {
                        layoutParams = ViewGroup.LayoutParams(
                            ViewGroup.LayoutParams.MATCH_PARENT,
                            ViewGroup.LayoutParams.MATCH_PARENT
                        )
                        // COMPATIBLE (TextureView) avoids SurfaceView z-order punch-through with BlendMode.Clear
                        implementationMode = PreviewView.ImplementationMode.COMPATIBLE
                        scaleType = PreviewView.ScaleType.FILL_CENTER
                    }
                    val cameraProviderFuture = ProcessCameraProvider.getInstance(viewCtx)
                    cameraProviderFuture.addListener({
                        if (isDisposed.get()) return@addListener
                        runCatching {
                            val provider = cameraProviderFuture.get()
                            if (isDisposed.get()) {
                                runCatching { provider.unbindAll() }
                                return@addListener
                            }
                            cameraProvider = provider

                            val cameraSelector = when {
                                runCatching { provider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA) }.getOrDefault(false) ->
                                    CameraSelector.DEFAULT_BACK_CAMERA
                                runCatching { provider.hasCamera(CameraSelector.DEFAULT_FRONT_CAMERA) }.getOrDefault(false) ->
                                    CameraSelector.DEFAULT_FRONT_CAMERA
                                else -> throw IllegalStateException("No available back or front camera")
                            }

                            val analysisResolutionSelector = ResolutionSelector.Builder()
                                .setResolutionStrategy(
                                    ResolutionStrategy(
                                        AndroidSize(1280, 720),
                                        ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER
                                    )
                                )
                                .build()

                            val preview = Preview.Builder().build().also {
                                it.surfaceProvider = previewView.surfaceProvider
                            }
                            val analysis = ImageAnalysis.Builder()
                                .setResolutionSelector(analysisResolutionSelector)
                                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                                .build()
                                .also { imageAnalysis ->
                                    if (!analyzerExecutor.isShutdown) {
                                        imageAnalysis.setAnalyzer(analyzerExecutor) { imageProxy ->
                                            analyzeImageProxy(
                                                imageProxy = imageProxy,
                                                delivered = delivered,
                                                isDisposed = isDisposed,
                                                onDecoded = { decoded ->
                                                    ContextCompat.getMainExecutor(viewCtx).execute {
                                                        if (!isDisposed.get()) {
                                                            onQrScanned(decoded)
                                                        }
                                                    }
                                                }
                                            )
                                        }
                                    }
                                }

                            provider.unbindAll()
                            if (isDisposed.get()) return@addListener
                            val camera = provider.bindToLifecycle(
                                lifecycleOwner,
                                cameraSelector,
                                preview,
                                analysis
                            )
                            boundCamera = camera
                            hasFlashUnit = camera.cameraInfo.hasFlashUnit()

                            // Trigger initial center focus & allow tap-to-focus on monitor QR codes.
                            previewView.post {
                                runCatching {
                                    val w = previewView.width.toFloat().coerceAtLeast(1f)
                                    val h = previewView.height.toFloat().coerceAtLeast(1f)
                                    val centerPt = previewView.meteringPointFactory.createPoint(w / 2f, h / 2f)
                                    val action = FocusMeteringAction.Builder(centerPt)
                                        .setAutoCancelDuration(3, TimeUnit.SECONDS)
                                        .build()
                                    camera.cameraControl.startFocusAndMetering(action)
                                }
                            }
                            previewView.setOnTouchListener { v, event ->
                                if (event.action == MotionEvent.ACTION_UP) {
                                    v.performClick()
                                    runCatching {
                                        val pt = previewView.meteringPointFactory.createPoint(event.x, event.y)
                                        val action = FocusMeteringAction.Builder(pt)
                                            .setAutoCancelDuration(3, TimeUnit.SECONDS)
                                            .build()
                                        camera.cameraControl.startFocusAndMetering(action)
                                    }
                                }
                                true
                            }
                        }.onFailure { err ->
                            if (!isDisposed.get()) {
                                AppLogger.e("QrScanner", "Failed to bind CameraX preview", err)
                                cameraError = true
                                statusText = context.getString(R.string.qr_scan_camera_error)
                            }
                        }
                    }, ContextCompat.getMainExecutor(viewCtx))
                    previewView
                }
            )

            // Translucent viewfinder frame with corner brackets
            QrViewfinderMask(modifier = Modifier.fillMaxSize())
        } else {
            // Permission denied or camera unavailable fallback UI
            Column(
                modifier = Modifier
                    .align(Alignment.Center)
                    .padding(horizontal = 32.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                Icon(
                    imageVector = Icons.Default.QrCodeScanner,
                    contentDescription = null,
                    tint = Color.White,
                    modifier = Modifier.size(56.dp)
                )
                Text(
                    text = context.getString(R.string.qr_scan_permission_title),
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.Bold,
                    color = Color.White,
                    textAlign = TextAlign.Center
                )
                Text(
                    text = if (cameraError) {
                        context.getString(R.string.qr_scan_camera_error)
                    } else {
                        context.getString(R.string.qr_scan_permission_desc)
                    },
                    style = MaterialTheme.typography.bodySmall,
                    color = Color.White.copy(alpha = 0.85f),
                    textAlign = TextAlign.Center
                )
                if (!hasCameraPermission) {
                    Button(
                        onClick = { cameraPermissionLauncher.launch(Manifest.permission.CAMERA) }
                    ) {
                        Text(context.getString(R.string.qr_scan_grant_camera))
                    }
                }
            }
        }

        // Top controls bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .safeDrawingPadding()
                .padding(horizontal = 16.dp, vertical = 12.dp)
                .align(Alignment.TopCenter),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            Surface(
                color = Color.Black.copy(alpha = 0.55f),
                shape = CircleShape
            ) {
                IconButton(onClick = onDismiss) {
                    Icon(
                        imageVector = Icons.Default.Close,
                        contentDescription = context.getString(R.string.qr_scan_close),
                        tint = Color.White
                    )
                }
            }

            Surface(
                color = Color.Black.copy(alpha = 0.55f),
                shape = RoundedCornerShape(20.dp)
            ) {
                Text(
                    text = context.getString(R.string.qr_scan_title),
                    color = Color.White,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp)
                )
            }

            if (hasCameraPermission && hasFlashUnit && !cameraError) {
                Surface(
                    color = Color.Black.copy(alpha = 0.55f),
                    shape = CircleShape
                ) {
                    IconButton(
                        onClick = {
                            val next = !torchEnabled
                            torchEnabled = next
                            runCatching { boundCamera?.cameraControl?.enableTorch(next) }
                        }
                    ) {
                        Icon(
                            imageVector = if (torchEnabled) Icons.Default.FlashOn else Icons.Default.FlashOff,
                            contentDescription = context.getString(
                                if (torchEnabled) R.string.qr_scan_torch_off else R.string.qr_scan_torch_on
                            ),
                            tint = if (torchEnabled) Color(0xFFFBBF24) else Color.White
                        )
                    }
                }
            } else {
                Spacer(modifier = Modifier.size(48.dp))
            }
        }

        // Bottom hint & Gallery picker action
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .safeDrawingPadding()
                .padding(horizontal = 24.dp, vertical = 24.dp)
                .align(Alignment.BottomCenter),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Surface(
                color = Color.Black.copy(alpha = 0.65f),
                shape = RoundedCornerShape(12.dp)
            ) {
                Text(
                    text = statusText ?: context.getString(R.string.qr_scan_hint),
                    color = Color.White,
                    style = MaterialTheme.typography.bodySmall,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 10.dp)
                )
            }

            Row(
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                FilledTonalButton(
                    onClick = { galleryPickerLauncher.launch("image/*") }
                ) {
                    Icon(Icons.Default.PhotoLibrary, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(modifier = Modifier.width(8.dp))
                    Text(context.getString(R.string.qr_scan_pick_gallery))
                }
                OutlinedButton(
                    onClick = onDismiss
                ) {
                    Text(
                        text = context.getString(R.string.qr_scan_close),
                        color = Color.White
                    )
                }
            }
        }
    }
}

private fun decodeDownsampledBitmap(context: Context, uri: Uri, maxDim: Int = 1600): Bitmap? {
    val boundsOptions = BitmapFactory.Options().apply {
        inJustDecodeBounds = true
    }
    context.contentResolver.openInputStream(uri)?.use { stream ->
        BitmapFactory.decodeStream(stream, null, boundsOptions)
    } ?: return null

    val rawW = boundsOptions.outWidth
    val rawH = boundsOptions.outHeight
    if (rawW <= 0 || rawH <= 0) return null

    var sampleSize = 1
    while (maxOf(rawW, rawH) / sampleSize > maxDim) {
        sampleSize *= 2
    }

    val decodeOptions = BitmapFactory.Options().apply {
        inSampleSize = sampleSize
        inPreferredConfig = Bitmap.Config.ARGB_8888
    }
    return context.contentResolver.openInputStream(uri)?.use { stream ->
        BitmapFactory.decodeStream(stream, null, decodeOptions)
    }
}

@Composable
private fun QrViewfinderMask(modifier: Modifier = Modifier) {
    Canvas(
        modifier = modifier.graphicsLayer(compositingStrategy = CompositingStrategy.Offscreen)
    ) {
        val boxSide = minOf(size.width, size.height) * 0.68f
        val left = (size.width - boxSide) / 2f
        val top = (size.height - boxSide) / 2f
        val cornerRadius = 20.dp.toPx()

        // Dimmed background
        drawRect(color = Color.Black.copy(alpha = 0.52f))

        // Clear viewfinder cutout
        drawRoundRect(
            color = Color.Transparent,
            topLeft = Offset(left, top),
            size = Size(boxSide, boxSide),
            cornerRadius = CornerRadius(cornerRadius, cornerRadius),
            blendMode = BlendMode.Clear
        )

        // Subtle outer border
        drawRoundRect(
            color = Color.White.copy(alpha = 0.35f),
            topLeft = Offset(left, top),
            size = Size(boxSide, boxSide),
            cornerRadius = CornerRadius(cornerRadius, cornerRadius),
            style = Stroke(width = 1.5.dp.toPx())
        )

        // Crisp corner accent brackets
        val bracketLen = 28.dp.toPx()
        val strokeW = 4.dp.toPx()
        val accent = Color(0xFF38BDF8)

        // Top-left
        drawLine(accent, Offset(left, top + bracketLen), Offset(left, top), strokeW, StrokeCap.Round)
        drawLine(accent, Offset(left, top), Offset(left + bracketLen, top), strokeW, StrokeCap.Round)
        // Top-right
        drawLine(accent, Offset(left + boxSide - bracketLen, top), Offset(left + boxSide, top), strokeW, StrokeCap.Round)
        drawLine(accent, Offset(left + boxSide, top), Offset(left + boxSide, top + bracketLen), strokeW, StrokeCap.Round)
        // Bottom-left
        drawLine(accent, Offset(left, top + boxSide - bracketLen), Offset(left, top + boxSide), strokeW, StrokeCap.Round)
        drawLine(accent, Offset(left, top + boxSide), Offset(left + bracketLen, top + boxSide), strokeW, StrokeCap.Round)
        // Bottom-right
        drawLine(accent, Offset(left + boxSide - bracketLen, top + boxSide), Offset(left + boxSide, top + boxSide), strokeW, StrokeCap.Round)
        drawLine(accent, Offset(left + boxSide, top + boxSide - bracketLen), Offset(left + boxSide, top + boxSide), strokeW, StrokeCap.Round)
    }
}

private fun analyzeImageProxy(
    imageProxy: ImageProxy,
    delivered: AtomicBoolean,
    isDisposed: AtomicBoolean,
    onDecoded: (String) -> Unit
) {
    try {
        if (delivered.get() || isDisposed.get()) return
        val yPlane = imageProxy.planes.firstOrNull() ?: return
        val width = imageProxy.width
        val height = imageProxy.height
        val yBytes = extractYPlaneBytes(yPlane, width, height)
        val decoded = QrTools.decodeQrFromYuv(yBytes, width, height)
        if (!decoded.isNullOrBlank() && !isDisposed.get() && delivered.compareAndSet(false, true)) {
            AppLogger.i("QrScanner", "Live camera decoded QR (${decoded.length} chars)")
            onDecoded(decoded)
        }
    } catch (_: Throwable) {
        // Ignore single-frame decode errors
    } finally {
        imageProxy.close()
    }
}

private fun extractYPlaneBytes(
    plane: ImageProxy.PlaneProxy,
    width: Int,
    height: Int
): ByteArray {
    val buffer = plane.buffer
    val rowStride = plane.rowStride
    val pixelStride = plane.pixelStride
    val output = ByteArray(width * height)
    if (rowStride == width && pixelStride == 1) {
        buffer.rewind()
        buffer.get(output, 0, output.size.coerceAtMost(buffer.remaining()))
        return output
    }
    val rowData = ByteArray(rowStride)
    buffer.rewind()
    for (row in 0 until height) {
        val bytesToRead = minOf(rowStride, buffer.remaining())
        if (bytesToRead <= 0) break
        buffer.get(rowData, 0, bytesToRead)
        val destOffset = row * width
        if (pixelStride == 1) {
            System.arraycopy(rowData, 0, output, destOffset, minOf(width, bytesToRead))
        } else {
            for (col in 0 until width) {
                val srcIdx = col * pixelStride
                if (srcIdx < bytesToRead) {
                    output[destOffset + col] = rowData[srcIdx]
                }
            }
        }
    }
    return output
}
