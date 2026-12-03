use w2w_proto::{DiagnosticSeverity, DiagnosticTriplet, NatType, NetworkProfile, Platform};

/// Generate a structured [`DiagnosticTriplet`] from local and remote network profiles.
///
/// Produces neutral, actionable connection guidance, including a warning when a mobile
/// (Android / iOS) cellular endpoint has no Overlay interface available.
pub fn diagnose_connection(
    local: &NetworkProfile,
    remote: &NetworkProfile,
    failure_hint: Option<&str>,
) -> DiagnosticTriplet {
    let local_net = local.summary();
    let remote_net = remote.summary();

    let both_have_overlay = !local.overlay_ips.is_empty() && !remote.overlay_ips.is_empty();
    let both_have_ipv6 = local.has_global_ipv6 && remote.has_global_ipv6;
    let mobile_cellular_no_overlay = (matches!(local.platform, Platform::Android | Platform::Ios)
        && local.is_cellular
        && local.overlay_ips.is_empty())
        || (matches!(remote.platform, Platform::Android | Platform::Ios)
            && remote.is_cellular
            && remote.overlay_ips.is_empty());

    // 1. UDP completely blocked on either side
    if local.nat_type == NatType::UdpBlocked || remote.nat_type == NatType::UdpBlocked {
        return DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: failure_hint
                .unwrap_or("UDP traffic appears blocked on one or both networks; direct WebRTC P2P cannot be established.")
                .to_string(),
            suggested_action:
                "Allow outbound/inbound UDP in your firewall or switch to Wi-Fi / an Overlay network (e.g. Tailscale, WireGuard, ZeroTier, EasyTier)."
                    .to_string(),
            severity: DiagnosticSeverity::Error,
        };
    }

    // 2. Mobile (Android/iOS) cellular without Overlay
    if mobile_cellular_no_overlay {
        let severity = if failure_hint.is_some() {
            DiagnosticSeverity::Error
        } else {
            DiagnosticSeverity::Warning
        };
        return DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: failure_hint
                .unwrap_or("Mobile (Android/iOS) endpoint is on cellular (4G/5G) without an Overlay interface; carrier-grade NAT and short UDP timeouts may disrupt direct P2P.")
                .to_string(),
            suggested_action:
                "Switch mobile device to Wi-Fi, or enable an Overlay mesh (Tailscale / EasyTier / ZeroTier) on both devices for direct routing."
                    .to_string(),
            severity,
        };
    }

    // 3. Double Symmetric NAT without Overlay or IPv6
    if local.nat_type == NatType::Symmetric
        && remote.nat_type == NatType::Symmetric
        && !both_have_overlay
        && !both_have_ipv6
    {
        return DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: failure_hint
                .unwrap_or("Both endpoints are behind Symmetric NAT with no shared IPv6 or Overlay path; serverless UDP hole-punching is unlikely to succeed.")
                .to_string(),
            suggested_action:
                "Enable IPv6 on both networks, or connect both devices to an Overlay network (Tailscale / ZeroTier / WireGuard / EasyTier)."
                    .to_string(),
            severity: DiagnosticSeverity::Error,
        };
    }

    // 4. Explicit runtime failure hint even on otherwise reachable paths
    if let Some(hint) = failure_hint {
        let suggested = if both_have_overlay {
            "Both endpoints have Overlay interfaces; verify they belong to the same mesh network and that the host accepted the session."
        } else if both_have_ipv6 {
            "Both endpoints have global IPv6; check whether the router or OS firewall blocks inbound IPv6 UDP, or try an Overlay network."
        } else {
            "Verify that the full Offer/Answer handshake completed and the host accepted the session, or retry over LAN / Overlay."
        };
        return DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: hint.to_string(),
            suggested_action: suggested.to_string(),
            severity: DiagnosticSeverity::Error,
        };
    }

    // 5. Healthy path recommendations
    if both_have_overlay {
        DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: "OK: Overlay interfaces detected on both endpoints.".to_string(),
            suggested_action: "Preferring Overlay addresses for direct encrypted WebRTC P2P."
                .to_string(),
            severity: DiagnosticSeverity::Info,
        }
    } else if both_have_ipv6 {
        DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: "OK: Global IPv6 unicast available on both endpoints.".to_string(),
            suggested_action: "Direct IPv6 or LAN WebRTC P2P path is available.".to_string(),
            severity: DiagnosticSeverity::Info,
        }
    } else if local.nat_type == NatType::Symmetric || remote.nat_type == NatType::Symmetric {
        DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: "One endpoint is behind Symmetric NAT; direct WAN P2P may be limited."
                .to_string(),
            suggested_action:
                "If connection times out, enable IPv6 or an Overlay network (Tailscale / EasyTier)."
                    .to_string(),
            severity: DiagnosticSeverity::Warning,
        }
    } else {
        DiagnosticTriplet {
            local_net,
            remote_net,
            failure_reason: "OK: Network profile supports LAN and STUN-assisted P2P.".to_string(),
            suggested_action:
                "Use one-click LAN discovery on local networks, or exchange w2w1 offline codes across WAN."
                    .to_string(),
            severity: DiagnosticSeverity::Info,
        }
    }
}

/// Convenience helper for local-only pre-flight self-diagnosis (e.g. `w2w-netcheck probe`).
pub fn diagnose_single_endpoint(local: &NetworkProfile) -> DiagnosticTriplet {
    let hypothetical_peer = NetworkProfile {
        platform: Platform::Linux,
        has_lan_ipv4: true,
        has_global_ipv6: local.has_global_ipv6,
        overlay_ips: local.overlay_ips.clone(),
        nat_type: NatType::FullCone,
        is_cellular: false,
        public_endpoints: Vec::new(),
    };
    let mut triplet = diagnose_connection(local, &hypothetical_peer, None);
    triplet.remote_net = "unknown (local pre-flight)".to_string();
    triplet
}
