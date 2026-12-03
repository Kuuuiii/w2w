//! Direct encrypted UDP Gaming Mode transport engine.
//!
//! Provides:
//! - P-256 ECDH + RFC 5869 HKDF-SHA256 key derivation bound to the session 4-digit SAS code ([`crypto`]).
//! - Zero-allocation in-place AES-128-GCM ([`GamingCipher`]) with 64-packet sliding-window anti-replay.
//! - Burst-resilient striped XOR FEC ([`FecStripeBuilder`]) and fixed 8-frame O(1) retransmit ring
//!   ([`UdpRetransmitRing`]) for low-RTT (`< 4 ms`) selective NACK recovery ([`fec`]).
//! - Zero-allocation 4-slot receiver ring ([`UdpMediaReassembler`]) with automatic FEC recovery ([`reassembler`]).
//! - 50Hz delay-gradient congestion controller ([`DelayGradientCC`], [`congestion`]).
//! - 2 MiB tuned UDP socket wrapper ([`GamingUdpSocket`]), Windows high-resolution waitable timer pacer
//!   ([`HighResPacer`], never calls `timeBeginPeriod`), and bidirectional encrypted reachability probe
//!   ([`probe_udp_peer`], [`socket`]).

pub mod congestion;
pub mod crypto;
pub mod fec;
pub mod reassembler;
pub mod rs_fec;
pub mod socket;

/// Number of pre-allocated frame slots in [`UdpMediaReassembler`].
pub const REASSEMBLER_SLOTS: usize = 4;

/// Maximum data shards per frame supported by [`UdpMediaReassembler`] (`16 * 64 = 1024` shards ≈ 1.12 MiB).
pub const MAX_SHARDS_PER_FRAME: usize = 1024;

/// Maximum FEC parity shards tracked per frame slot (`2 * 64 = 128`).
pub const MAX_PARITY_SHARDS: usize = 128;

/// Pre-allocated frame byte buffer capacity per reassembler slot (512 KiB; 2 MiB across 4 slots).
pub const DEFAULT_SLOT_CAPACITY: usize = 512 * 1024;

/// Number of fixed O(1) frame slots in [`UdpRetransmitRing`].
pub const RETRANSMIT_RING_SLOTS: usize = 8;

/// Pre-allocated byte capacity per retransmit slot (256 KiB; 2 MiB across 8 slots).
pub const DEFAULT_RETRANSMIT_SLOT_CAPACITY: usize = 256 * 1024;

/// Best-effort UDP socket send/receive buffer target (2 MiB).
pub const GAMING_UDP_SOCKET_BUF_BYTES: i32 = 2 * 1024 * 1024;

/// RTT threshold in microseconds below which selective NACK is emitted instead of IDR recovery.
pub const NACK_RTT_THRESHOLD_US: u64 = 4_000;

pub use congestion::{CcDecision, DelayGradientCC};
pub use crypto::{
    decode_pubkey_sec1_b64, derive_gaming_keys, GamingCipher, GamingKeypair, GamingSessionKeys,
    UDP_ANTI_REPLAY_WINDOW,
};
pub use fec::{FecStripeBuilder, RetransmitFrameMeta, UdpRetransmitRing};
pub use reassembler::{CompletedFrameMeta, ReassemblyAction, UdpMediaReassembler};
pub use rs_fec::{
    cauchy_coeff, compute_group_count, compute_k_group, compute_p_group, CauchyRsDecoder,
    CauchyRsEncoder, RS_MAX_GROUPS, RS_MAX_K, RS_MAX_P,
};
pub use socket::{handle_probe_ping, probe_udp_peer, GamingUdpSocket, HighResPacer};
