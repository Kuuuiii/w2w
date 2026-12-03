package com.w2w.app.network

import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.VideoCodec
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import java.net.InetAddress

/**
 * Shared encrypted Gaming UDP channel negotiator deduplicating Offer/Accept validation,
 * ECDH+HKDF peer key setup, loop startup, and 1000 ms UDP reachability probing with automatic
 * TCP DirectStream fallback for both Host and Controller roles.
 */
object GamingChannelNegotiator {
    const val DEFAULT_PROBE_TIMEOUT_MS: Long = 1000L

    data class ActiveChannelResult(
        val transport: GamingUdpTransport,
        val acceptMessage: ControlMessage.GamingChannelAccept,
        val selectedCodec: VideoCodec,
        val acceptedFps: Int
    )

    fun buildDeclinedAccept(
        selectedCodec: VideoCodec = VideoCodec.H264,
        acceptedFps: Int = 60
    ): ControlMessage.GamingChannelAccept = ControlMessage.GamingChannelAccept(
        udpPort = 0,
        pubkeySec1B64 = "",
        selectedCodec = selectedCodec,
        acceptedFps = acceptedFps,
        accepted = false
    )

    /**
     * Handles an incoming [ControlMessage.GamingChannelOffer] for either Host or Controller:
     * validates peer info, binds a local [GamingUdpTransport], derives ECDH/HKDF keys,
     * and returns [ActiveChannelResult] (or `null` if setup fails).
     */
    fun acceptOffer(
        isHost: Boolean,
        peerHost: InetAddress?,
        offer: ControlMessage.GamingChannelOffer,
        sasCode: String,
        localMaxRefreshHz: Int,
        supportsHevc: Boolean,
        fecEnabled: Boolean
    ): ActiveChannelResult? {
        if (peerHost == null || offer.udpPort !in 1..65535 || offer.pubkeySec1B64.isBlank()) {
            return null
        }

        val selectedCodec = if (offer.preferredCodec == VideoCodec.HEVC && supportsHevc) {
            VideoCodec.HEVC
        } else {
            VideoCodec.H264
        }
        val acceptedFps = minOf(offer.targetFps.coerceIn(30, 240), localMaxRefreshHz.coerceIn(30, 240))

        val udp = runCatching { GamingUdpTransport(isHost = isHost) }.getOrElse { err ->
            AppLogger.w("GamingNegotiator", "Failed to bind Gaming UDP socket: ${err.message}")
            return null
        }

        val configured = runCatching {
            udp.configurePeer(
                peerHost = peerHost,
                peerPort = offer.udpPort,
                peerPubkeySec1B64 = offer.pubkeySec1B64,
                sasCode = sasCode.ifBlank { "0000" },
                initialBitrateKbps = offer.targetBitrateKbps
            )
            true
        }.getOrElse { err ->
            AppLogger.w("GamingNegotiator", "Failed to derive Gaming UDP keys: ${err.message}")
            udp.close()
            false
        }
        if (!configured) return null

        udp.fecEnabled = fecEnabled
        val acceptMsg = ControlMessage.GamingChannelAccept(
            udpPort = udp.localPort,
            pubkeySec1B64 = udp.localKeyPair.pubkeySec1B64,
            selectedCodec = selectedCodec,
            acceptedFps = acceptedFps,
            accepted = true
        )
        return ActiveChannelResult(udp, acceptMsg, selectedCodec, acceptedFps)
    }

    /**
     * Completes an outgoing offer once the peer returns [ControlMessage.GamingChannelAccept].
     */
    fun configureFromAccept(
        udp: GamingUdpTransport,
        peerHost: InetAddress?,
        accept: ControlMessage.GamingChannelAccept,
        sasCode: String
    ): Boolean {
        if (!accept.accepted || accept.udpPort !in 1..65535 || accept.pubkeySec1B64.isBlank() || peerHost == null) {
            return false
        }
        return runCatching {
            udp.configurePeer(
                peerHost = peerHost,
                peerPort = accept.udpPort,
                peerPubkeySec1B64 = accept.pubkeySec1B64,
                sasCode = sasCode.ifBlank { "0000" }
            )
            true
        }.getOrElse { err ->
            AppLogger.w("GamingNegotiator", "Gaming UDP ECDH/HKDF setup failed: ${err.message}")
            false
        }
    }

    /**
     * Starts UDP RX/feedback loops, optionally executes [beforeProbe] (e.g. synchronously sending
     * `GamingChannelAccept` before starting the probe timer), and runs the authenticated
     * reachability probe (default 1000 ms).
     */
    fun startAndProbe(
        scope: CoroutineScope,
        udp: GamingUdpTransport,
        timeoutMs: Long = DEFAULT_PROBE_TIMEOUT_MS,
        beforeProbe: (suspend () -> Boolean)? = null,
        onMediaFrame: ((MediaFrame) -> Unit)? = null,
        onAudioFrame: ((AudioFrame) -> Unit)? = null,
        onBinaryInput: ((GamingUdpProtocol.BinaryInputEvent) -> Unit)? = null,
        onRttUpdatedMs: ((Long) -> Unit)? = null,
        onKeyframeRequested: (() -> Unit)? = null,
        onBitrateRecommendationBps: ((Int) -> Unit)? = null,
        onFrameTelemetry: ((GamingUdpProtocol.FrameTelemetryPacket) -> Unit)? = null,
        onProbeFinished: (reachable: Boolean) -> Unit
    ): Job {
        udp.startLoops(
            scope = scope,
            onMediaFrame = onMediaFrame,
            onAudioFrame = onAudioFrame,
            onBinaryInput = onBinaryInput,
            onRttUpdatedMs = onRttUpdatedMs,
            onKeyframeRequested = onKeyframeRequested,
            onBitrateRecommendationBps = onBitrateRecommendationBps,
            onFrameTelemetry = onFrameTelemetry
        )
        return scope.launch(Dispatchers.IO) {
            if (beforeProbe != null && !beforeProbe()) {
                onProbeFinished(false)
                return@launch
            }
            val reachable = udp.probeReachability(timeoutMs = timeoutMs)
            onProbeFinished(reachable)
        }
    }
}
