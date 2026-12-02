//! Pure-Rust leaf Windows COM / D3D11 / DXGI / Media Foundation / dynamic DLL loader layer.
//!
//! Depends ONLY on `std` and `windows-sys`, completely eliminating COM duplication between
//! `platform::windows`, `gpu_win`, and `audio::windows`.

pub mod d3d11;
pub mod loaders;
pub mod mf;
pub mod unknown;

pub use d3d11::{
    create_d3d11_device, create_d3d11_texture2d, create_d3d11_video_device, create_dxgi_factory1,
    D3d11Context, D3d11Device, D3d11Texture2D, DuplicationFrameGuard, DxgiDuplication,
    MappedSubresource,
};
pub use mf::{
    CodecApi, Locked2dBuffer, LockedMediaBuffer, MfActivate, MfAttributes, MfGuard, MfMediaBuffer,
    MfSample, MfTransform,
};
pub use unknown::{CoInitGuard, Guid, HResult, PropVariant, Unknown, S_FALSE, S_OK};

/// Compile-time ABI layout assertions for critical COM value types.
const _: () = {
    assert!(std::mem::size_of::<Guid>() == 16);
    assert!(std::mem::size_of::<PropVariant>() == 24);
};
