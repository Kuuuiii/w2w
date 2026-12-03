//! Windows GPU adapter and Media Foundation Hardware MFT capability probing.
//!
//! Performs real `IMFActivate::ActivateObject` smoke probes (and immediately shuts down the
//! activated MFT) so missing Microsoft Store HEVC/AV1 extensions or broken driver stubs are NEVER
//! falsely advertised over `ControlMessage::DisplayCapabilities` or capability bitmasks.

use std::sync::OnceLock;

use w2w_proto::{CODEC_BIT_AV1_8_420, CODEC_BIT_H264_8_420, CODEC_BIT_HEVC_8_420};

use crate::win_com::d3d11::create_dxgi_factory1;
use crate::win_com::mf::{
    enum_mft_activates, MfActivate, MfGuard, MftRegisterTypeInfo, MFT_CATEGORY_VIDEO_DECODER,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MF_MEDIA_TYPE_VIDEO, MF_VIDEO_FORMAT_H264,
    MF_VIDEO_FORMAT_HEVC,
};
use crate::win_com::{Guid, PropVariant};

/// FourCC Media Foundation subtype GUID for AV1 (`"AV01"`).
pub const MF_VIDEO_FORMAT_AV1: Guid = Guid::from_fcc(*b"AV01");

/// `CODECAPI_AVEncVideoGradualIntraRefresh` (`{8f347dee-cb0d-49ba-b462-db6927ee2101}`).
pub const CODECAPI_AV_ENC_VIDEO_GRADUAL_INTRA_REFRESH: Guid = Guid::new(
    0x8f34_7dee,
    0xcb0d,
    0x49ba,
    [0xb4, 0x62, 0xdb, 0x69, 0x27, 0xee, 0x21, 0x01],
);

/// Probed Windows hardware video & primary display capabilities.
#[derive(Debug, Clone)]
pub struct HwVideoCapabilities {
    pub h264_hw_enc: bool,
    pub hevc_hw_enc: bool,
    pub av1_hw_enc: bool,
    pub h264_hw_dec: bool,
    pub hevc_hw_dec: bool,
    pub av1_hw_dec: bool,
    pub h264_enc_name: String,
    pub hevc_enc_name: String,
    pub av1_enc_name: String,
    pub h264_dec_name: String,
    pub hevc_dec_name: String,
    pub av1_dec_name: String,
    /// Asymmetric hardware encoder codec bitmask (`w2w_proto::CODEC_BIT_*`).
    pub enc_codecs: u16,
    /// Asymmetric hardware decoder codec bitmask (`w2w_proto::CODEC_BIT_*`).
    pub dec_codecs: u16,
    /// True only if the hardware encoder MFT genuinely accepts `AVEncVideoGradualIntraRefresh`.
    pub supports_gdr_enc: bool,
    /// True if hardware H.264/HEVC decoders can consume gradual intra-refresh bitstreams.
    pub supports_gdr_dec: bool,
    /// True only when an HDR10 display + 10-bit pipeline is verified active (false until M3 HDR10).
    pub hdr10_display: bool,
    pub adapter_name: String,
    pub native_width: u16,
    pub native_height: u16,
    pub native_refresh_hz: u16,
}

impl Default for HwVideoCapabilities {
    fn default() -> Self {
        Self {
            h264_hw_enc: false,
            hevc_hw_enc: false,
            av1_hw_enc: false,
            h264_hw_dec: false,
            hevc_hw_dec: false,
            av1_hw_dec: false,
            h264_enc_name: String::new(),
            hevc_enc_name: String::new(),
            av1_enc_name: String::new(),
            h264_dec_name: String::new(),
            hevc_dec_name: String::new(),
            av1_dec_name: String::new(),
            enc_codecs: CODEC_BIT_H264_8_420,
            dec_codecs: CODEC_BIT_H264_8_420,
            supports_gdr_enc: false,
            supports_gdr_dec: false,
            hdr10_display: false,
            adapter_name: "Unknown GPU".into(),
            native_width: 1920,
            native_height: 1080,
            native_refresh_hz: 60,
        }
    }
}

/// Smoke-activate the first working MFT in `activates` to verify it is truly installed & loadable
/// (catches uninstalled Microsoft Store HEVC/AV1 extension stubs), optionally checking GDR support.
fn smoke_probe_mfts(activates: Vec<MfActivate>, check_gdr: bool) -> Option<(String, bool)> {
    for act in activates {
        let name = act.friendly_name();
        if let Ok(mft) = act.activate_transform() {
            let gdr_ok = if check_gdr {
                mft.query_codec_api()
                    .map(|api| {
                        api.set_value(
                            &CODECAPI_AV_ENC_VIDEO_GRADUAL_INTRA_REFRESH,
                            PropVariant::from_u32(10),
                        )
                        .is_ok()
                    })
                    .unwrap_or(false)
            } else {
                false
            };
            drop(mft);
            act.shutdown();
            return Some((name, gdr_ok));
        }
    }
    None
}

/// Probe primary GPU adapter name, native monitor mode, and verified Hardware MFT encode/decode
/// support (cached once per process for zero-cost repeated queries, with fresh monitor geometry).
pub fn probe_hw_video_capabilities() -> HwVideoCapabilities {
    static CACHED: OnceLock<HwVideoCapabilities> = OnceLock::new();
    let mut caps = CACHED
        .get_or_init(probe_hw_video_capabilities_uncached)
        .clone();
    // Always refresh live monitor geometry in case display mode / refresh rate changed.
    let (w, h, hz) = crate::platform::detect_local_display_capabilities();
    caps.native_width = w;
    caps.native_height = h;
    caps.native_refresh_hz = hz;
    caps
}

fn probe_hw_video_capabilities_uncached() -> HwVideoCapabilities {
    let mut caps = HwVideoCapabilities::default();
    let (w, h, hz) = crate::platform::detect_local_display_capabilities();
    caps.native_width = w;
    caps.native_height = h;
    caps.native_refresh_hz = hz;

    if let Ok(factory) = create_dxgi_factory1() {
        if let Ok(adapter1) = factory.enum_adapter1(0) {
            if let Ok(desc) = adapter1.get_desc1() {
                let end = desc
                    .description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.description.len());
                let name = String::from_utf16_lossy(&desc.description[..end]);
                if !name.trim().is_empty() {
                    caps.adapter_name = name;
                }
            }
        }
    }

    let mut enc_codecs: u16 = CODEC_BIT_H264_8_420; // Software OpenH264 fallback always available
    let mut dec_codecs: u16 = CODEC_BIT_H264_8_420;

    if let Ok(_mf_guard) = MfGuard::startup() {
        let hw_flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;

        let h264_type = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: MF_VIDEO_FORMAT_H264,
        };
        let hevc_type = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: MF_VIDEO_FORMAT_HEVC,
        };
        let av1_type = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: MF_VIDEO_FORMAT_AV1,
        };

        if let Ok(list) =
            enum_mft_activates(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, None, Some(&h264_type))
        {
            if let Some((name, gdr)) = smoke_probe_mfts(list, true) {
                caps.h264_hw_enc = true;
                caps.h264_enc_name = name;
                caps.supports_gdr_enc |= gdr;
                enc_codecs |= CODEC_BIT_H264_8_420;
            }
        }

        if let Ok(list) =
            enum_mft_activates(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, None, Some(&hevc_type))
        {
            if let Some((name, gdr)) = smoke_probe_mfts(list, true) {
                caps.hevc_hw_enc = true;
                caps.hevc_enc_name = name;
                caps.supports_gdr_enc |= gdr;
                enc_codecs |= CODEC_BIT_HEVC_8_420;
            }
        }

        if let Ok(list) =
            enum_mft_activates(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, None, Some(&av1_type))
        {
            if let Some((name, _)) = smoke_probe_mfts(list, false) {
                caps.av1_hw_enc = true;
                caps.av1_enc_name = name;
                enc_codecs |= CODEC_BIT_AV1_8_420;
            }
        }

        let dec_flags = MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_SORTANDFILTER;

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            dec_flags,
            Some(&h264_type),
            None,
        ) {
            if let Some((name, _)) = smoke_probe_mfts(list, false) {
                caps.h264_hw_dec = true;
                caps.h264_dec_name = name;
                dec_codecs |= CODEC_BIT_H264_8_420;
            }
        }

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            dec_flags,
            Some(&hevc_type),
            None,
        ) {
            if let Some((name, _)) = smoke_probe_mfts(list, false) {
                caps.hevc_hw_dec = true;
                caps.hevc_dec_name = name;
                dec_codecs |= CODEC_BIT_HEVC_8_420;
            }
        }

        if let Ok(list) =
            enum_mft_activates(MFT_CATEGORY_VIDEO_DECODER, dec_flags, Some(&av1_type), None)
        {
            if let Some((name, _)) = smoke_probe_mfts(list, false) {
                caps.av1_hw_dec = true;
                caps.av1_dec_name = name;
                dec_codecs |= CODEC_BIT_AV1_8_420;
            }
        }
    }

    caps.enc_codecs = enc_codecs;
    caps.dec_codecs = dec_codecs;
    caps.supports_gdr_dec = caps.h264_hw_dec || caps.hevc_hw_dec;
    caps.hdr10_display = false;
    caps
}
