package com.pastelwave.app

import android.content.Context
import android.graphics.Canvas
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Shader
import android.util.AttributeSet
import android.view.View

/** 旧版 canvas の波形描画を移植。点列は Rust（spectrum.rs）が計算する。 */
class WaveView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
) : View(context, attrs) {

    private val pts = FloatArray(Native.SPECTRUM_POINTS)
    private val path = Path()
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
    private var showing = false

    fun update(src: FloatArray) {
        src.copyInto(pts)
        showing = true
        invalidate()
    }

    fun clear() {
        if (showing) {
            showing = false
            invalidate()
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        val c = 0x8AB6F9
        paint.shader = LinearGradient(
            0f, 0f, 0f, h.toFloat(),
            intArrayOf(c, (0x66 shl 24) or c, (0xE6 shl 24) or c, (0x66 shl 24) or c, c),
            floatArrayOf(0f, 0.3f, 0.5f, 0.7f, 1f),
            Shader.TileMode.CLAMP,
        )
    }

    override fun onDraw(canvas: Canvas) {
        if (!showing) return
        val w = width.toFloat()
        val h = height.toFloat()
        val mid = h / 2
        val n = pts.size
        val last = n - 1
        fun x(i: Int) = w * i / last
        fun y(i: Int) = pts[i] * h * 0.25f

        path.reset()
        path.moveTo(0f, mid)
        for (i in 0 until last) {
            val xm = (x(i) + x(i + 1)) / 2
            val ym = mid - (y(i) + y(i + 1)) / 2
            path.quadTo(x(i), mid - y(i), xm, ym)
        }
        path.lineTo(x(last), mid - y(last))
        path.lineTo(w, mid)
        for (i in last downTo 1) {
            val xm = (x(i) + x(i - 1)) / 2
            val ym = mid + (y(i) + y(i - 1)) / 2
            path.quadTo(x(i), mid + y(i), xm, ym)
        }
        path.close()
        canvas.drawPath(path, paint)
    }
}
