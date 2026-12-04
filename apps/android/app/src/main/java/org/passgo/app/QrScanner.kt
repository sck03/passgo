package org.passgo.app

import android.graphics.BitmapFactory
import android.os.SystemClock
import android.util.Size
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

internal fun imageQr(data: ByteArray): String {
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(data,0,data.size,options)
    require(options.outWidth > 0 && options.outHeight > 0) { "图片格式无效" }
    options.inSampleSize = 1
    while (options.outWidth / options.inSampleSize > 1024 || options.outHeight / options.inSampleSize > 1024) options.inSampleSize *= 2
    options.inJustDecodeBounds = false
    val bitmap = requireNotNull(BitmapFactory.decodeByteArray(data,0,data.size,options))
    try {
        require(bitmap.width * bitmap.height <= 1048576)
        val pixels = IntArray(bitmap.width * bitmap.height)
        bitmap.getPixels(pixels,0,bitmap.width,0,0,bitmap.width,bitmap.height)
        val gray = ByteArray(pixels.size) { i -> val p=pixels[i]; (((p shr 16 and 255)*77+(p shr 8 and 255)*150+(p and 255)*29) shr 8).toByte() }
        return Native.decodeQr(gray,bitmap.width,bitmap.height).toString(Charsets.UTF_8).also { require(it.isNotEmpty()) { "未识别到唯一有效 HTTPS 二维码" } }
    } finally { bitmap.recycle() }
}

@Composable
internal fun QrScanner(onResult: (String) -> Unit, onClose: () -> Unit) {
    val context=LocalContext.current
    val owner=LocalLifecycleOwner.current
    var status by remember { mutableStateOf("对准一个 HTTPS 配置二维码。识别后仍需确认下载。") }
    val view=remember { PreviewView(context) }
    val found by rememberUpdatedState(onResult)
    DisposableEffect(owner,view) {
        val alive=AtomicBoolean(true); val delivered=AtomicBoolean(false)
        val executor=Executors.newSingleThreadExecutor()
        val main=ContextCompat.getMainExecutor(context)
        val future=ProcessCameraProvider.getInstance(context)
        var provider: ProcessCameraProvider?=null
        val preview=Preview.Builder().build().also { it.setSurfaceProvider(view.surfaceProvider) }
        @Suppress("DEPRECATION")
        val analysis=ImageAnalysis.Builder().setTargetResolution(Size(640,480)).setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST).build()
        var last=0L; var gray=ByteArray(0)
        analysis.setAnalyzer(executor) { image ->
            try {
                val now=SystemClock.elapsedRealtime()
                if (alive.get() && !delivered.get() && now-last>=300) {
                    last=now
                    val step=maxOf(1,(image.width+639)/640,(image.height+639)/640)
                    val width=image.width/step; val height=image.height/step
                    if(gray.size!=width*height) gray=ByteArray(width*height)
                    val plane=image.planes[0]; val buffer=plane.buffer; val start=buffer.position()
                    for(y in 0 until height) for(x in 0 until width) gray[y*width+x]=buffer.get(start+y*step*plane.rowStride+x*step*plane.pixelStride)
                    val text=Native.decodeQr(gray,width,height).toString(Charsets.UTF_8)
                    if(text.isNotEmpty() && delivered.compareAndSet(false,true)) main.execute { if(alive.get()) found(text) }
                }
            } catch (_: Exception) { /* A partial frame or undecodable QR is not an import. */ }
            finally { image.close() }
        }
        future.addListener({
            if(alive.get()) try {
                provider=future.get(); provider!!.bindToLifecycle(owner,CameraSelector.DEFAULT_BACK_CAMERA,preview,analysis)
            } catch (_: Exception) { status="摄像头不可用；可使用图片或粘贴 URL 导入。" }
        },main)
        onDispose { alive.set(false); analysis.clearAnalyzer(); provider?.unbind(preview,analysis); executor.shutdown() }
    }
    Dialog(onDismissRequest=onClose) {
        Surface { Column(Modifier.padding(16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)) {
            Text("摄像头扫码",style=MaterialTheme.typography.titleLarge)
            AndroidView(factory={view},modifier=Modifier.fillMaxWidth().height(300.dp))
            Text(status)
            TextButton(onClick=onClose){Text("关闭摄像头")}
        } }
    }
}
