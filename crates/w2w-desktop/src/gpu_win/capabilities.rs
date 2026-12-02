//! Windows GPU adapter and Media Foundation Hardware MFT capability probing.

use crate::win_com::d3d11::create_dxgi_factory1;
use crate::win_com::mf::{
    enum_mft_activates, MfGuard, MftRegisterTypeInfo, MFT_CATEGORY_VIDEO_DECODER,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MF_MEDIA_TYPE_VIDEO, MF_VIDEO_FORMAT_H264,
    MF_VIDEO_FORMAT_HEVC,
};

/// Probed Windows hardware video & primary display capabilities.
#[derive(Debug, Clone)]
pub struct HwVideoCapabilities {
    pub h264_hw_enc: bool,
    pub hevc_hw_enc: bool,
    pub h264_hw_dec: bool,
    pub hevc_hw_dec: bool,
    pub h264_enc_name: String,
    pub hevc_enc_name: String,
    pub h264_dec_name: String,
    pub hevc_dec_name: String,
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
            h264_hw_dec: false,
            hevc_hw_dec: false,
            h264_enc_name: String::new(),
            hevc_enc_name: String::new(),
            h264_dec_name: String::new(),
            hevc_dec_name: String::new(),
            adapter_name: "Unknown GPU".into(),
            native_width: 1920,
            native_height: 1080,
            native_refresh_hz: 60,
        }
    }
}

/// Probe primary GPU adapter name, native monitor mode, and Hardware MFT encode/decode support.
pub fn probe_hw_video_capabilities() -> HwVideoCapabilities {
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

        if let Ok(list) =
            enum_mft_activates(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, None, Some(&h264_type))
        {
            if let Some(first) = list.first() {
                caps.h264_hw_enc = true;
                caps.h264_enc_name = first.friendly_name();
            }
        }

        if let Ok(list) =
            enum_mft_activates(MFT_CATEGORY_VIDEO_ENCODER, hw_flags, None, Some(&hevc_type))
        {
            if let Some(first) = list.first() {
                caps.hevc_hw_enc = true;
                caps.hevc_enc_name = first.friendly_name();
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
            if let Some(first) = list.first() {
                caps.h264_hw_dec = true;
                caps.h264_dec_name = first.friendly_name();
            }
        }

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            dec_flags,
            Some(&hevc_type),
            None,
        ) {
            if let Some(first) = list.first() {
                caps.hevc_hw_dec = true;
                caps.hevc_dec_name = first.friendly_name();
            }
        }
    }

    caps
}
