//! Windows Pure-COM Zero-Copy GPU Pipeline (`gpu_win`):
//! - `com`: dynamic COM / D3D11 / DXGI / Media Foundation / D3DCompiler bindings + capability probe.
//! - `capture`: single-adapter Zero-Copy DXGI `DuplicateOutput1` + `ID3D11VideoProcessorBlt` NV12 ring.
//! - `mf_encoder`: universal Windows Media Foundation Hardware Async MFT Encoder (H.264 & HEVC).
//! - `mf_decoder`: universal Windows Media Foundation Hardware MFT Decoder (H.264 & HEVC).
//! - `d3d11_viewer`: dedicated Pure-D3D11 Flip-Model 240Hz Gaming Window + Raw Input + Pointer Lock.

pub mod capture;
pub mod com;
pub mod d3d11_viewer;
pub mod mf_decoder;
pub mod mf_encoder;

pub use capture::{create_test_nv12_texture, CapturedNv12Frame, ZeroCopyDxgiCapturer};
pub use com::{
    create_d3d11_video_device, probe_hw_video_capabilities, ComPtr, HwVideoCapabilities,
};
pub use d3d11_viewer::{D3d11GamingViewer, ViewerEncodedFrame};
pub use mf_decoder::{DecodedVramFrame, MfHwDecoder};
pub use mf_encoder::{MfEncoderConfig, MfHwEncoder};

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::Instant;
    use w2w_core::{
        derive_gaming_keys, GamingKeypair, ReassemblyAction, UdpMediaReassembler,
    };
    use w2w_proto::{
        MediaDataHeader, UdpPacketType, VideoCodec, FRAME_FLAG_GAMING_MODE, FRAME_FLAG_KEYFRAME,
        UDP_ENVELOPE_HEADER_LEN, UDP_MAX_DATAGRAM_LEN, UDP_MAX_SHARD_PAYLOAD,
        UDP_MEDIA_DATA_HEADER_LEN, UDP_MEDIA_MAGIC,
    };

    #[test]
    fn gpu_win_hw_capabilities_probe_reports_gpu_and_display() {
        let caps = probe_hw_video_capabilities();
        assert!(caps.native_width >= 320);
        assert!(caps.native_height >= 240);
        assert!(caps.native_refresh_hz >= 24);
        assert!(!caps.adapter_name.is_empty());
    }

    #[test]
    fn gpu_win_d3d11_test_nv12_and_hw_encode_decode_smoke() {
        let caps = probe_hw_video_capabilities();
        if !caps.h264_hw_enc {
            // Headless VM without hardware encoder: skip cleanly.
            return;
        }
        let (device, context) = create_d3d11_video_device().expect("D3D11 video device");
        let tex0 = create_test_nv12_texture(&device, 640, 360, 0).expect("test NV12 0");
        let tex1 = create_test_nv12_texture(&device, 640, 360, 1).expect("test NV12 1");

        let mut enc = MfHwEncoder::new(
            &device,
            MfEncoderConfig {
                codec: VideoCodec::H264,
                width: 640,
                height: 360,
                fps: 60,
                bitrate_bps: 4_000_000,
            },
        )
        .expect("MfHwEncoder H.264 init");

        let mut dec = MfHwDecoder::with_device(device.clone(), context.clone(), VideoCodec::H264, 640, 360)
            .expect("MfHwDecoder H.264 init");

        let mut bitstream = Vec::with_capacity(256 * 1024);
        let mut decoded_any = false;
        for i in 0..8u32 {
            let tex = if i % 2 == 0 { &tex0 } else { &tex1 };
            let _kf = enc
                .encode_vram_nv12(tex, i == 0, &mut bitstream)
                .expect("encode_vram_nv12");
            if !bitstream.is_empty() {
                if let Some(frame) = dec.decode_to_vram_nv12(&bitstream).expect("decode_to_vram_nv12") {
                    assert_eq!(frame.width, 640);
                    assert_eq!(frame.height, 360);
                    decoded_any = true;
                }
            }
        }
        assert!(decoded_any, "expected at least one decoded VRAM NV12 frame");

        // Verify live in-place bitrate adjustment does not error or break encoding.
        enc.set_bitrate_live(6_000_000);
        assert_eq!(enc.current_bitrate_bps(), 6_000_000);
    }

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    fn current_process_rss_mb() -> f64 {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut pmc = ProcessMemoryCounters::default();
        pmc.cb = size_of::<ProcessMemoryCounters>() as u32;
        unsafe {
            if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
                return pmc.working_set_size as f64 / (1024.0 * 1024.0);
            }
        }
        0.0
    }

    fn run_codec_1080p_240fps_bench(
        device: &ComPtr,
        context: &ComPtr,
        nv12_ring: &[ComPtr],
        codec: VideoCodec,
        total_frames: u32,
    ) -> Result<(), String> {
        let width = 1920u32;
        let height = 1080u32;
        let fps = 240u32;
        let bitrate_bps = 30_000_000u32;

        let mut enc = MfHwEncoder::new(
            device,
            MfEncoderConfig {
                codec,
                width,
                height,
                fps,
                bitrate_bps,
            },
        )?;
        let mut dec = MfHwDecoder::with_device(
            device.clone(),
            context.clone(),
            codec,
            width,
            height,
        )
        .ok();

        // Set up real P-256 ECDH + HKDF + AES-128-GCM W2U ciphers + 4-slot reassembler.
        let host_kp = GamingKeypair::generate();
        let ctrl_kp = GamingKeypair::generate();
        let shared = host_kp
            .diffie_hellman(&ctrl_kp.public_key_sec1())
            .map_err(|e| e.to_string())?;
        let keys = derive_gaming_keys(
            &shared,
            "2400",
            &host_kp.public_key_sec1(),
            &ctrl_kp.public_key_sec1(),
        );
        let (mut host_tx, _) = keys.host_ciphers();
        let (_, mut ctrl_rx) = keys.controller_ciphers();
        let mut reasm = UdpMediaReassembler::new();

        let mut bitstream = Vec::with_capacity(512 * 1024);
        let mut dgram = [0u8; UDP_MAX_DATAGRAM_LEN];

        // Warmup 8 frames to stabilize clocks, MFT queues, and buffer capacities.
        for i in 0..8u32 {
            let tex = &nv12_ring[(i as usize) % nv12_ring.len()];
            let _ = enc.encode_vram_nv12(tex, i == 0, &mut bitstream)?;
            if !bitstream.is_empty() {
                if let Some(d) = dec.as_mut() {
                    let _ = d.decode_to_vram_nv12(&bitstream)?;
                }
            }
        }

        let mut encode_total_us: u128 = 0;
        let mut crypto_reasm_total_us: u128 = 0;
        let mut decode_total_us: u128 = 0;
        let mut encoded_frames: u32 = 0;
        let mut decoded_frames: u32 = 0;
        let mut total_encoded_bytes: usize = 0;

        let e2e_start = Instant::now();
        for f in 0..total_frames {
            let tex = &nv12_ring[(f as usize) % nv12_ring.len()];

            // 1. Zero-Copy VRAM NV12 -> Hardware MF Async MFT Encode
            let t0 = Instant::now();
            let is_kf = enc.encode_vram_nv12(tex, f % 240 == 0, &mut bitstream)?;
            encode_total_us += t0.elapsed().as_micros();

            if bitstream.is_empty() {
                continue;
            }
            encoded_frames += 1;
            total_encoded_bytes += bitstream.len();

            // 2. W2U Sharding + In-Place AES-128-GCM Seal/Open + 4-Slot Reassembly
            let t1 = Instant::now();
            let data_shards = bitstream.len().div_ceil(UDP_MAX_SHARD_PAYLOAD);
            let flags = FRAME_FLAG_GAMING_MODE | if is_kf { FRAME_FLAG_KEYFRAME } else { 0 };
            let mut completed_slot: Option<usize> = None;

            for shard_idx in 0..data_shards {
                let start = shard_idx * UDP_MAX_SHARD_PAYLOAD;
                let end = (start + UDP_MAX_SHARD_PAYLOAD).min(bitstream.len());
                let chunk = &bitstream[start..end];
                let md_hdr = MediaDataHeader {
                    frame_seq: f + 1,
                    shard_idx: shard_idx as u16,
                    data_shards: data_shards as u16,
                    parity_shards: 0,
                    codec: codec.as_u8(),
                    flags,
                    width: width as u16,
                    height: height as u16,
                    timestamp_us: (f as u64) * 4_166,
                    shard_len: chunk.len() as u16,
                };
                md_hdr
                    .encode_into(&mut dgram[UDP_ENVELOPE_HEADER_LEN..])
                    .map_err(|e| e.to_string())?;
                let pt_off = UDP_ENVELOPE_HEADER_LEN + UDP_MEDIA_DATA_HEADER_LEN;
                dgram[pt_off..pt_off + chunk.len()].copy_from_slice(chunk);
                let pt_len = UDP_MEDIA_DATA_HEADER_LEN + chunk.len();
                let wire_len = host_tx
                    .seal_in_place(
                        UDP_MEDIA_MAGIC,
                        UdpPacketType::MediaData.as_u8(),
                        &mut dgram,
                        pt_len,
                    )
                    .map_err(|e| e.to_string())?;

                let (_env, open_len) = ctrl_rx
                    .open_in_place(&mut dgram, wire_len)
                    .map_err(|e| e.to_string())?;
                let dec_hdr = MediaDataHeader::decode(
                    &dgram[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + open_len],
                )
                .map_err(|e| e.to_string())?;
                let payload_slice = &dgram[UDP_ENVELOPE_HEADER_LEN + UDP_MEDIA_DATA_HEADER_LEN
                    ..UDP_ENVELOPE_HEADER_LEN + open_len];
                if let ReassemblyAction::Completed(slot) =
                    reasm.push_data_shard(&dec_hdr, payload_slice)
                {
                    completed_slot = Some(slot);
                }
            }
            crypto_reasm_total_us += t1.elapsed().as_micros();

            // 3. Hardware MF MFT Decode -> Zero-Copy VRAM NV12 (when OS decoder MFT is installed)
            if let Some(slot) = completed_slot {
                if let Some(d) = dec.as_mut() {
                    let frame_slice = reasm
                        .frame_bytes(slot)
                        .ok_or("missing completed reassembler slot")?;
                    let t2 = Instant::now();
                    if let Some(vram) = d.decode_to_vram_nv12(frame_slice)? {
                        if vram.width == width && vram.height == height {
                            decoded_frames += 1;
                        }
                    }
                    decode_total_us += t2.elapsed().as_micros();
                }
                reasm.release_slot(slot);
            }
        }
        let e2e_total_ms = e2e_start.elapsed().as_secs_f64() * 1000.0;

        let n = encoded_frames.max(1) as f64;
        let enc_ms = (encode_total_us as f64 / 1000.0) / n;
        let enc_fps = 1000.0 / enc_ms.max(0.001);
        let crypto_ms = (crypto_reasm_total_us as f64 / 1000.0) / n;
        let e2e_ms = e2e_total_ms / n;
        let e2e_fps = 1000.0 / e2e_ms.max(0.001);
        let avg_kb = (total_encoded_bytes as f64 / n) / 1024.0;
        let rss_mb = current_process_rss_mb();

        println!("------------------------------------------------------------------");
        println!("Codec            : {:?}", codec);
        println!("Encoder MFT      : {}", enc.mft_name());
        if let Some(d) = dec.as_ref() {
            let dec_ms = (decode_total_us as f64 / 1000.0) / decoded_frames.max(1) as f64;
            let dec_fps = 1000.0 / dec_ms.max(0.001);
            println!("Decoder MFT      : {} (d3d11_hw={})", d.mft_name(), d.is_d3d11_hw());
            println!("Frames           : encoded={encoded_frames}, decoded={decoded_frames} (1920x1080)");
            println!("Encode           : {enc_ms:.3} ms/frame  ({enc_fps:.1} FPS max)");
            println!("W2U Crypto+Reasm : {crypto_ms:.3} ms/frame");
            println!("Decode (VRAM)    : {dec_ms:.3} ms/frame  ({dec_fps:.1} FPS max)");
            println!("Full E2E Pipe    : {e2e_ms:.3} ms/frame  ({e2e_fps:.1} FPS sustained)");
            assert!(decoded_frames >= total_frames - 8, "too few decoded frames");
            assert!(dec_fps >= 240.0, "{codec:?} HW decode FPS {dec_fps:.1} < 240 FPS target!");
        } else {
            println!("Decoder MFT      : (not installed on this Windows host; encode + W2U verified)");
            println!("Frames           : encoded={encoded_frames} (1920x1080)");
            println!("Encode           : {enc_ms:.3} ms/frame  ({enc_fps:.1} FPS max)");
            println!("W2U Crypto+Reasm : {crypto_ms:.3} ms/frame");
            println!("Encode+W2U Pipe  : {e2e_ms:.3} ms/frame  ({e2e_fps:.1} FPS sustained)");
        }
        println!("Avg Frame Size   : {avg_kb:.1} KiB ({:.2} Mbps @ 240fps)", avg_kb * 8.0 * 240.0 / 1024.0);
        println!("Process RSS      : {rss_mb:.1} MiB");

        assert!(encoded_frames >= total_frames - 4, "too few encoded frames");
        assert!(enc_fps >= 240.0, "{codec:?} HW encode FPS {enc_fps:.1} < 240 FPS target!");
        assert!(e2e_ms < 10.0, "{codec:?} E2E pipeline {e2e_ms:.3}ms >= 10ms target!");
        Ok(())
    }

    #[test]
    #[ignore]
    fn bench_gaming_1080p_240fps_hw_mft_pipeline() {
        let caps = probe_hw_video_capabilities();
        println!("==================================================================");
        println!("w2w v1.1.0 Gaming Mode 1080p@240fps Real Hardware MFT Benchmark");
        println!("GPU Adapter      : {}", caps.adapter_name);
        println!(
            "Native Display   : {}x{} @ {} Hz",
            caps.native_width, caps.native_height, caps.native_refresh_hz
        );
        println!(
            "HW Capabilities  : H264_enc={} ({}), HEVC_enc={} ({}), H264_dec={}, HEVC_dec={}",
            caps.h264_hw_enc,
            caps.h264_enc_name,
            caps.hevc_hw_enc,
            caps.hevc_enc_name,
            caps.h264_hw_dec,
            caps.hevc_hw_dec
        );

        let (device, context) = create_d3d11_video_device().expect("D3D11 video device");
        // Pre-allocate 6 moving 1920x1080 NV12 VRAM textures to exercise inter-frame motion estimation.
        let nv12_ring: Vec<ComPtr> = (0..6u32)
            .map(|p| create_test_nv12_texture(&device, 1920, 1080, p).expect("test 1080p NV12"))
            .collect();

        if caps.h264_hw_enc {
            run_codec_1080p_240fps_bench(&device, &context, &nv12_ring, VideoCodec::H264, 240)
                .expect("H.264 1080p@240fps benchmark failed");
        }
        if caps.hevc_hw_enc {
            run_codec_1080p_240fps_bench(&device, &context, &nv12_ring, VideoCodec::Hevc, 240)
                .expect("HEVC 1080p@240fps benchmark failed");
        }
        println!("==================================================================");
    }
}
