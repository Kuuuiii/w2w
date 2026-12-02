package com.w2w.app.controller

import com.w2w.app.network.GamingUdpTransport
import com.w2w.app.network.P2pSession
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.PointerAction
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Single-consumer ordered FIFO dispatcher for both TCP JSON [ControlMessage]s and
 * Gaming UDP (`W2I`) binary input packets (`MouseRel`, `MouseAbs`, `KeyScan`).
 *
 * Eliminates coroutine-per-move spawning and `inputSeq` race/reordering while coalescing
 * consecutive high-frequency relative/absolute move events to prevent input latency buildup.
 */
internal class ControllerInputDispatcher(
    private val scope: CoroutineScope,
    private val sessionProvider: () -> P2pSession?,
    private val udpProvider: () -> GamingUdpTransport?
) {
    private sealed class OutboundItem {
        data class TcpControl(val message: ControlMessage) : OutboundItem()
        data class UdpMouseRel(
            val dx: Int,
            val dy: Int,
            val buttonsMask: Int,
            val changedMask: Int,
            val wheelV: Int,
            val wheelH: Int
        ) : OutboundItem()

        data class UdpMouseAbs(
            val xU16: Int,
            val yU16: Int,
            val action: Int,
            val button: Int,
            val wheelV: Short
        ) : OutboundItem()

        data class UdpKeyScan(
            val hidUsage: Int,
            val pressed: Boolean,
            val modifiers: Int,
            val activeCount: Int,
            val activeKeys: ByteArray
        ) : OutboundItem()
    }

    private val lock = Any()
    private val queue = ArrayDeque<OutboundItem>(64)
    private val signal = Channel<Unit>(Channel.CONFLATED)
    private var consumerJob: Job? = null

    fun start() {
        if (consumerJob?.isActive == true) return
        consumerJob = scope.launch(Dispatchers.IO) {
            while (isActive) {
                signal.receive()
                while (isActive) {
                    val item = synchronized(lock) {
                        if (queue.isNotEmpty()) queue.removeFirst() else null
                    } ?: break
                    dispatchItem(item)
                }
            }
        }
    }

    fun enqueueControl(message: ControlMessage) {
        synchronized(lock) {
            if (message is ControlMessage.PointerEvent && message.action == PointerAction.MOVE) {
                val tail = queue.lastOrNull()
                if (tail is OutboundItem.TcpControl &&
                    tail.message is ControlMessage.PointerEvent &&
                    tail.message.action == PointerAction.MOVE &&
                    tail.message.button == message.button
                ) {
                    queue.removeLast()
                }
            }
            evictOldestMoveIfFullLocked()
            queue.addLast(OutboundItem.TcpControl(message))
        }
        signal.trySend(Unit)
    }

    fun enqueueUdpMouseRel(
        dx: Int,
        dy: Int,
        buttonsMask: Int,
        changedMask: Int,
        wheelV: Int,
        wheelH: Int
    ) {
        synchronized(lock) {
            // Coalesce consecutive pure-delta relative moves with no button/wheel changes
            if (changedMask == 0 && wheelV == 0 && wheelH == 0) {
                val tail = queue.lastOrNull()
                if (tail is OutboundItem.UdpMouseRel &&
                    tail.changedMask == 0 &&
                    tail.wheelV == 0 &&
                    tail.wheelH == 0 &&
                    tail.buttonsMask == buttonsMask
                ) {
                    queue.removeLast()
                    queue.addLast(
                        OutboundItem.UdpMouseRel(
                            dx = tail.dx + dx,
                            dy = tail.dy + dy,
                            buttonsMask = buttonsMask,
                            changedMask = 0,
                            wheelV = 0,
                            wheelH = 0
                        )
                    )
                    signal.trySend(Unit)
                    return
                }
            }
            evictOldestMoveIfFullLocked()
            queue.addLast(OutboundItem.UdpMouseRel(dx, dy, buttonsMask, changedMask, wheelV, wheelH))
        }
        signal.trySend(Unit)
    }

    fun enqueueUdpMouseAbs(
        xU16: Int,
        yU16: Int,
        action: Int,
        button: Int,
        wheelV: Short
    ) {
        synchronized(lock) {
            if (action == 0) {
                val tail = queue.lastOrNull()
                if (tail is OutboundItem.UdpMouseAbs && tail.action == 0 && tail.button == button) {
                    queue.removeLast()
                }
            }
            evictOldestMoveIfFullLocked()
            queue.addLast(OutboundItem.UdpMouseAbs(xU16, yU16, action, button, wheelV))
        }
        signal.trySend(Unit)
    }

    fun enqueueUdpKeyScan(
        hidUsage: Int,
        pressed: Boolean,
        modifiers: Int,
        activeCount: Int,
        activeKeys: ByteArray
    ) {
        synchronized(lock) {
            evictOldestMoveIfFullLocked()
            queue.addLast(
                OutboundItem.UdpKeyScan(
                    hidUsage = hidUsage,
                    pressed = pressed,
                    modifiers = modifiers,
                    activeCount = activeCount,
                    activeKeys = activeKeys.copyOf()
                )
            )
        }
        signal.trySend(Unit)
    }

    fun clear() {
        synchronized(lock) {
            queue.clear()
        }
    }

    fun stop() {
        clear()
        consumerJob?.cancel()
        consumerJob = null
    }

    private fun evictOldestMoveIfFullLocked() {
        if (queue.size < MAX_QUEUE_SIZE) return
        val iter = queue.iterator()
        while (iter.hasNext()) {
            val item = iter.next()
            val isDroppableMove = when (item) {
                is OutboundItem.TcpControl ->
                    item.message is ControlMessage.PointerEvent && item.message.action == PointerAction.MOVE
                is OutboundItem.UdpMouseRel ->
                    item.changedMask == 0 && item.wheelV == 0 && item.wheelH == 0
                is OutboundItem.UdpMouseAbs -> item.action == 0
                is OutboundItem.UdpKeyScan -> false
            }
            if (isDroppableMove) {
                iter.remove()
                return
            }
        }
    }

    private fun dispatchItem(item: OutboundItem) {
        when (item) {
            is OutboundItem.TcpControl -> {
                val session = sessionProvider()
                if (session != null && !session.isClosed) {
                    session.sendControl(item.message)
                }
            }

            is OutboundItem.UdpMouseRel -> {
                val udp = udpProvider()
                if (udp != null && udp.isActiveAndVerified) {
                    udp.sendMouseRel(
                        dx = item.dx,
                        dy = item.dy,
                        buttonsMask = item.buttonsMask,
                        changedMask = item.changedMask,
                        wheelV = item.wheelV,
                        wheelH = item.wheelH
                    )
                }
            }

            is OutboundItem.UdpMouseAbs -> {
                val udp = udpProvider()
                if (udp != null && udp.isActiveAndVerified) {
                    udp.sendMouseAbs(
                        xU16 = item.xU16,
                        yU16 = item.yU16,
                        action = item.action,
                        button = item.button,
                        wheelV = item.wheelV
                    )
                }
            }

            is OutboundItem.UdpKeyScan -> {
                val udp = udpProvider()
                if (udp != null && udp.isActiveAndVerified) {
                    udp.sendKeyScan(
                        hidUsage = item.hidUsage,
                        pressed = item.pressed,
                        modifiers = item.modifiers,
                        activeCount = item.activeCount,
                        activeKeys = item.activeKeys
                    )
                }
            }
        }
    }

    companion object {
        private const val MAX_QUEUE_SIZE = 128
    }
}
