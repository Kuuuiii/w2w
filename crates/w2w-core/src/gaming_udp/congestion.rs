//! 50Hz delay-gradient + loss congestion controller tuned for Gaming Mode.

#![forbid(unsafe_code)]

use w2w_proto::{FeedbackPacket, UDP_MAX_DATAGRAM_LEN};

/// Control output produced by [`DelayGradientCC`] on each 50Hz [`FeedbackPacket`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CcDecision {
    pub target_bitrate_kbps: u32,
    pub fec_ratio: f32,
    pub pacing_us: u32,
}

/// 50Hz delay-gradient + loss congestion controller tuned for Gaming Mode (LAN 240Hz up to 80 Mbps
/// with 0% FEC overhead when clean, instant 15–25% striped FEC & 0.85x backoff under loss/queuing).
#[derive(Debug, Clone)]
pub struct DelayGradientCC {
    target_bitrate_kbps: u32,
    min_bitrate_kbps: u32,
    max_bitrate_kbps: u32,
    fec_ratio: f32,
    rtt_us: u64,
    loss_permille: u16,
    last_recv_delta_us: i32,
}

impl DelayGradientCC {
    /// Positive one-way delay gradient threshold (2 ms) indicating router queue build-up.
    pub const DELAY_GRADIENT_THRESHOLD_US: i32 = 2_000;
    /// Loss threshold (30‰ = 3%) triggering multiplicative bitrate decrease.
    pub const HIGH_LOSS_PERMILLE: u16 = 30;
    /// Unified congestion-control target bitrate ceiling in bits per second (80 Mbps).
    pub const MAX_TARGET_BITRATE_BPS: u64 = 80_000_000;
    /// Unified congestion-control target bitrate ceiling in kilobits per second (80,000 kbps).
    pub const MAX_TARGET_BITRATE_KBPS: u32 = (Self::MAX_TARGET_BITRATE_BPS / 1_000) as u32;

    /// Create a controller bounded by `[min_kbps, max_kbps]` (capped at [`Self::MAX_TARGET_BITRATE_KBPS`] = 80 Mbps)
    /// starting at `initial_kbps`.
    pub fn new(initial_kbps: u32, min_kbps: u32, max_kbps: u32) -> Self {
        let min_b = min_kbps.clamp(1_000, Self::MAX_TARGET_BITRATE_KBPS);
        let max_b = max_kbps.clamp(min_b, Self::MAX_TARGET_BITRATE_KBPS);
        let init_b = initial_kbps.clamp(min_b, max_b);
        Self {
            target_bitrate_kbps: init_b,
            min_bitrate_kbps: min_b,
            max_bitrate_kbps: max_b,
            fec_ratio: 0.0,
            rtt_us: 1_000,
            loss_permille: 0,
            last_recv_delta_us: 0,
        }
    }

    /// Current target bitrate in bits per second (`<= 80_000_000 bps`).
    pub fn target_bitrate_bps(&self) -> u64 {
        u64::from(self.target_bitrate_kbps) * 1_000
    }

    /// Configured maximum target bitrate in bits per second (`<= 80_000_000 bps`).
    pub fn max_bitrate_bps(&self) -> u64 {
        u64::from(self.max_bitrate_kbps) * 1_000
    }

    /// Process a 50Hz [`FeedbackPacket`] and freshly measured `rtt_us`, returning updated rate/FEC/pacing.
    pub fn on_feedback(&mut self, fb: &FeedbackPacket, rtt_us: u64) -> CcDecision {
        // EWMA RTT (7/8 old + 1/8 new) after initial sample.
        self.rtt_us = if self.rtt_us == 0 {
            rtt_us
        } else {
            (self.rtt_us * 7 + rtt_us) / 8
        };
        self.loss_permille = fb.loss_permille;
        self.last_recv_delta_us = fb.recv_delta_us;

        // 1. FEC ratio: 0.0 on lossless LAN; 0.15..=0.25 RS/striped FEC on any loss or burst loss.
        if fb.loss_permille == 0 && !fb.has_burst_loss() {
            self.fec_ratio = 0.0;
        } else if fb.has_burst_loss() {
            let extra = ((fb.loss_permille.saturating_sub(5)) as f32) * 0.005;
            self.fec_ratio = (0.20 + extra).clamp(0.20, 0.25);
        } else {
            // Smoothly scale from 0.15 (1..=10‰) up to 0.25 (>= 30‰).
            let extra = ((fb.loss_permille.saturating_sub(10)) as f32) * 0.005;
            self.fec_ratio = (0.15 + extra).clamp(0.15, 0.25);
        }

        // 2. Bitrate adaptation: multiplicative decrease on queue growth or heavy loss; gentle ramp when clean.
        if fb.recv_delta_us > Self::DELAY_GRADIENT_THRESHOLD_US
            || fb.loss_permille > Self::HIGH_LOSS_PERMILLE
        {
            let decreased = ((self.target_bitrate_kbps as f64) * 0.85).round() as u32;
            self.target_bitrate_kbps =
                decreased.clamp(self.min_bitrate_kbps, self.max_bitrate_kbps);
        } else if fb.loss_permille == 0 && fb.recv_delta_us <= Self::DELAY_GRADIENT_THRESHOLD_US {
            // Additive + gentle multiplicative ramp (+5% or +1000 kbps, whichever is larger).
            let step = (self.target_bitrate_kbps / 20).max(1_000);
            self.target_bitrate_kbps = self
                .target_bitrate_kbps
                .saturating_add(step)
                .clamp(self.min_bitrate_kbps, self.max_bitrate_kbps);
        }

        self.current_decision()
    }

    /// Current congestion control output without mutating state.
    pub fn current_decision(&self) -> CcDecision {
        CcDecision {
            target_bitrate_kbps: self.target_bitrate_kbps,
            fec_ratio: self.fec_ratio,
            pacing_us: Self::compute_pacing_us(self.target_bitrate_kbps),
        }
    }

    /// Smoothed RTT estimate in microseconds.
    pub fn rtt_us(&self) -> u64 {
        self.rtt_us
    }

    /// Latest reported loss in permille (`0..=1000`).
    pub fn loss_permille(&self) -> u16 {
        self.loss_permille
    }

    fn compute_pacing_us(bitrate_kbps: u32) -> u32 {
        // 1200-byte datagram = 9600 bits; time_us = 9600 * 1000 / bitrate_kbps.
        let us = (UDP_MAX_DATAGRAM_LEN as u64 * 8 * 1_000) / (bitrate_kbps.max(1) as u64);
        (us as u32).clamp(50, 5_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_gradient_cc_ramps_on_clean_lan_and_backs_off_on_congestion() {
        let mut cc = DelayGradientCC::new(20_000, 4_000, 80_000);

        // Clean LAN: 0% loss, low delay gradient -> fec_ratio = 0.0, bitrate ramps toward 80 Mbps
        let clean_fb = FeedbackPacket {
            last_frame_seq: 1,
            echoed_ts_us: 1000,
            recv_delta_us: 100,
            loss_permille: 0,
            recv_bitrate_kbps: 20_000,
            flags: 0,
        };
        let d1 = cc.on_feedback(&clean_fb, 800);
        assert_eq!(d1.fec_ratio, 0.0);
        assert!(d1.target_bitrate_kbps > 20_000);

        for _ in 0..40 {
            cc.on_feedback(&clean_fb, 800);
        }
        let d_max = cc.current_decision();
        assert_eq!(d_max.target_bitrate_kbps, 80_000);
        assert_eq!(d_max.fec_ratio, 0.0);

        // Congestion spike: positive delay gradient > 2000us + 15 permille loss -> FEC 0.15..=0.25 & 0.85x backoff
        let congested_fb = FeedbackPacket {
            last_frame_seq: 50,
            echoed_ts_us: 50_000,
            recv_delta_us: 3_500,
            loss_permille: 15,
            recv_bitrate_kbps: 50_000,
            flags: 0,
        };
        let d_cong = cc.on_feedback(&congested_fb, 5_000);
        assert!((0.15..=0.25).contains(&d_cong.fec_ratio));
        assert_eq!(d_cong.target_bitrate_kbps, 68_000); // 80_000 * 0.85

        // Sustained heavy loss clamps cleanly to min_bitrate_kbps (4000)
        let heavy_loss_fb = FeedbackPacket {
            loss_permille: 50,
            recv_delta_us: 500,
            ..congested_fb
        };
        for _ in 0..30 {
            cc.on_feedback(&heavy_loss_fb, 8_000);
        }
        let d_min = cc.current_decision();
        assert_eq!(d_min.target_bitrate_kbps, 4_000);
        assert!((0.15..=0.25).contains(&d_min.fec_ratio));
    }

    #[test]
    fn delay_gradient_cc_enforces_80mbps_ceiling_and_burst_loss_fec() {
        // Attempting to configure above 80 Mbps clamps cleanly to 80_000_000 bps (80_000 kbps)
        let mut cc = DelayGradientCC::new(120_000, 4_000, 200_000);
        assert_eq!(cc.max_bitrate_bps(), 80_000_000);
        assert_eq!(cc.target_bitrate_bps(), 80_000_000);
        assert_eq!(
            cc.current_decision().target_bitrate_kbps,
            DelayGradientCC::MAX_TARGET_BITRATE_KBPS
        );

        let burst_fb = FeedbackPacket {
            last_frame_seq: 10,
            echoed_ts_us: 10_000,
            recv_delta_us: 200,
            loss_permille: 5,
            recv_bitrate_kbps: 70_000,
            flags: w2w_proto::FEEDBACK_FLAG_BURST_LOSS,
        };
        let d = cc.on_feedback(&burst_fb, 1_200);
        assert!(d.fec_ratio >= 0.20 && d.fec_ratio <= 0.25);
    }
}
