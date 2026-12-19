package com.pastelwave.app

import android.annotation.SuppressLint
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.widget.AdapterView
import android.widget.ListView

/**
 * ListView の行を長押し → 上下にドラッグで並べ替える。
 * 指の下の行と入れ替わるたびに onMove(from, to) を呼ぶ（その場で保存される）。
 * 端に近づくと自動でスクロールする。
 */
class DragReorder(
    private val list: ListView,
    private val onMove: (from: Int, to: Int) -> Boolean,
    private val onDragChanged: (draggingPosition: Int) -> Unit,
) {
    var draggingPosition = -1
        private set
    private var lastY = 0f
    private val edge = 56 * list.resources.displayMetrics.density

    private val autoScroll = object : Runnable {
        override fun run() {
            if (draggingPosition < 0) return
            val speed = when {
                lastY < edge -> -((edge - lastY) / edge * 24).toInt() - 4
                lastY > list.height - edge -> ((lastY - (list.height - edge)) / edge * 24).toInt() + 4
                else -> 0
            }
            if (speed != 0 && list.canScrollList(if (speed > 0) 1 else -1)) {
                list.scrollListBy(speed)
                track(lastY)
            }
            list.postOnAnimation(this)
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    fun attach() {
        list.onItemLongClickListener = AdapterView.OnItemLongClickListener { _, view, pos, _ ->
            if (pos < 0 || pos >= (list.adapter?.count ?: 0)) return@OnItemLongClickListener false
            draggingPosition = pos
            view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            list.parent?.requestDisallowInterceptTouchEvent(true)
            onDragChanged(pos)
            list.postOnAnimation(autoScroll)
            true
        }
        list.setOnTouchListener { _, ev ->
            if (draggingPosition < 0) return@setOnTouchListener false
            when (ev.actionMasked) {
                MotionEvent.ACTION_MOVE -> {
                    lastY = ev.y
                    track(ev.y)
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    end()
                    // ListView 側の押下状態を解除
                    val cancel = MotionEvent.obtain(ev).apply { action = MotionEvent.ACTION_CANCEL }
                    list.onTouchEvent(cancel)
                    cancel.recycle()
                }
            }
            true // ドラッグ中はスクロールやタップに渡さない
        }
    }

    private fun track(y: Float) {
        val target = list.pointToPosition(list.width / 2, y.toInt().coerceIn(0, list.height - 1))
        if (target == ListView.INVALID_POSITION || target == draggingPosition) return
        val count = list.adapter?.count ?: 0
        if (target >= count) return
        if (onMove(draggingPosition, target)) {
            draggingPosition = target
            list.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
            onDragChanged(target)
        }
    }

    private fun end() {
        draggingPosition = -1
        list.removeCallbacks(autoScroll)
        onDragChanged(-1)
    }
}
