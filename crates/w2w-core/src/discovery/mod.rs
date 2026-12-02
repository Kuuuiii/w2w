pub mod lan;
pub mod overlay;
pub mod stun;

pub use lan::{
    compute_directed_broadcast_v4, is_lan_broadcast_candidate, start_lan_discovery,
    start_lan_discovery_with_pause, DiscoveredPeer, LanDiscoverer, DEFAULT_PEER_TTL,
};
pub use overlay::{
    classify_interface_ip, is_cgnat_overlay_v4, is_overlay_interface_name, is_tailscale_ipv6,
    AddressKind, LocalInterfaceInfo, OverlayScanner,
};
pub use stun::{
    build_binding_request, build_binding_response, classify_nat, parse_binding_response,
    StunClient, StunProbeReport, DEFAULT_STUN_SERVER_A, DEFAULT_STUN_SERVER_B,
};
