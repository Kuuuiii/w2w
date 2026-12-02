//! Shared Windows Media Foundation Async/Sync MFT event-pump and `ProcessOutput` driver.
//!
//! Deduplicates MFT activation, async unlock, `METransformNeedInput`/`METransformHaveOutput`
//! event pumping, `ProcessOutput` buffer allocation, and teardown ordering shared by both
//! `MfHwEncoder` and `MfHwDecoder`.

use crate::win_com::mf::{
    MfActivate, MfDxgiDeviceManager, MfEventGenerator, MfGuard, MfSample, MfTransform,
    ME_TRANSFORM_HAVE_OUTPUT, ME_TRANSFORM_NEED_INPUT, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_EVENT_FLAG_NO_WAIT, MF_E_NOTACCEPTING,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_LOW_LATENCY, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
};

/// Unlock an async MFT if advertised and request `MF_LOW_LATENCY`. Returns `true` if async.
pub fn unlock_mft_if_async(mft: &MfTransform) -> Result<bool, String> {
    let mut is_async = false;
    if let Ok(attrs) = mft.get_attributes() {
        if attrs.get_uint32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
            attrs
                .set_uint32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(|hr| format!("MF_TRANSFORM_ASYNC_UNLOCK failed: 0x{:08X}", hr as u32))?;
            is_async = true;
        }
        let _ = attrs.set_uint32(&MF_LOW_LATENCY, 1);
    }
    Ok(is_async)
}

/// Parameters for starting [`MfStreamPipeline`].
pub struct MfPipelineInit {
    pub is_async: bool,
    pub force_provides_samples: bool,
    pub min_output_buf_size: u32,
    pub role_label: &'static str,
}

/// Action returned by the caller's `MF_E_TRANSFORM_STREAM_CHANGE` handler.
pub enum StreamChangeAction {
    /// Update output buffer sizing and return `Ok(None)` for this frame (encoder behavior).
    Done {
        force_provides_samples: bool,
        min_buf_size: u32,
    },
    /// Update output buffer sizing and immediately retry `ProcessOutput` (decoder behavior).
    Retry {
        force_provides_samples: bool,
        min_buf_size: u32,
    },
}

/// Shared lifecycle & streaming pump for an active Media Foundation `IMFTransform`.
///
/// Field drop order is strictly enforced:
/// `event_gen` -> `mft` -> `activate` -> `_dxgi_mgr` -> `_mf` (`MFShutdown` LAST!).
pub struct MfStreamPipeline {
    event_gen: Option<MfEventGenerator>,
    mft: Option<MfTransform>,
    activate: MfActivate,
    _dxgi_mgr: Option<MfDxgiDeviceManager>,
    is_async: bool,
    provides_samples: bool,
    output_buf_size: u32,
    need_input_tokens: u32,
    role_label: &'static str,
    _mf: MfGuard,
}

impl MfStreamPipeline {
    /// Start streaming (`NOTIFY_BEGIN_STREAMING` + `NOTIFY_START_OF_STREAM`) and build the pipeline.
    pub fn start(
        mft: MfTransform,
        activate: MfActivate,
        dxgi_mgr: Option<MfDxgiDeviceManager>,
        init: MfPipelineInit,
    ) -> Result<Self, String> {
        let stream_info = mft.get_output_stream_info(0).unwrap_or_default();
        let provides_samples = init.force_provides_samples
            || (stream_info.dw_flags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))
                != 0;
        let output_buf_size = stream_info.cb_size.max(init.min_output_buf_size);

        let event_gen =
            if init.is_async {
                Some(mft.query_event_generator().map_err(|hr| {
                    format!("QI IMFMediaEventGenerator failed: 0x{:08X}", hr as u32)
                })?)
            } else {
                None
            };

        mft.process_message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|hr| format!("NOTIFY_BEGIN_STREAMING failed: 0x{:08X}", hr as u32))?;
        mft.process_message(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|hr| format!("NOTIFY_START_OF_STREAM failed: 0x{:08X}", hr as u32))?;

        let own_mf = MfGuard::startup()?;

        Ok(Self {
            event_gen,
            mft: Some(mft),
            activate,
            _dxgi_mgr: dxgi_mgr,
            is_async: init.is_async,
            provides_samples,
            output_buf_size,
            need_input_tokens: 0,
            role_label: init.role_label,
            _mf: own_mf,
        })
    }

    pub fn is_async(&self) -> bool {
        self.is_async
    }

    /// Submit one input `MfSample` and drain the latest ready output `MfSample`.
    pub fn process_frame<F>(
        &mut self,
        sample_in: &MfSample,
        drain_all_sync: bool,
        mut on_stream_change: F,
    ) -> Result<Option<MfSample>, String>
    where
        F: FnMut(&MfTransform) -> Result<StreamChangeAction, String>,
    {
        if self.is_async {
            let event_gen = self
                .event_gen
                .as_ref()
                .ok_or("async MFT missing IMFMediaEventGenerator")?
                .clone();

            let mut pre_sample: Option<MfSample> = None;
            while self.need_input_tokens == 0 {
                let ev = event_gen.get_event_type(0).map_err(|hr| {
                    format!(
                        "IMFMediaEventGenerator::GetEvent({}) failed: 0x{:08X}",
                        self.role_label, hr as u32
                    )
                })?;
                match ev {
                    ME_TRANSFORM_NEED_INPUT => self.need_input_tokens += 1,
                    ME_TRANSFORM_HAVE_OUTPUT => {
                        if let Some(s) = self.drain_one_output(&mut on_stream_change)? {
                            pre_sample = Some(s);
                        }
                    }
                    _ => {}
                }
            }

            self.need_input_tokens -= 1;
            {
                let mft = self.mft.as_ref().ok_or("MFT already dropped")?;
                mft.process_input(0, sample_in).map_err(|hr| {
                    format!(
                        "Async IMFTransform::ProcessInput({}) failed: 0x{:08X}",
                        self.role_label, hr as u32
                    )
                })?;
            }

            if let Some(s) = pre_sample {
                if let Ok(ME_TRANSFORM_HAVE_OUTPUT) =
                    event_gen.get_event_type(MF_EVENT_FLAG_NO_WAIT)
                {
                    if let Some(s2) = self.drain_one_output(&mut on_stream_change)? {
                        return Ok(Some(s2));
                    }
                }
                return Ok(Some(s));
            }

            for _ in 0..8 {
                let ev = event_gen.get_event_type(0).map_err(|hr| {
                    format!(
                        "IMFMediaEventGenerator::GetEvent({}) failed: 0x{:08X}",
                        self.role_label, hr as u32
                    )
                })?;
                match ev {
                    ME_TRANSFORM_HAVE_OUTPUT => {
                        return self.drain_one_output(&mut on_stream_change);
                    }
                    ME_TRANSFORM_NEED_INPUT => {
                        self.need_input_tokens += 1;
                        match event_gen.get_event_type(MF_EVENT_FLAG_NO_WAIT) {
                            Ok(ME_TRANSFORM_HAVE_OUTPUT) => {
                                return self.drain_one_output(&mut on_stream_change);
                            }
                            Ok(ME_TRANSFORM_NEED_INPUT) => {
                                self.need_input_tokens += 1;
                                return Ok(None);
                            }
                            Err(MF_E_NO_EVENTS_AVAILABLE) | Err(_) | Ok(_) => {
                                return Ok(None);
                            }
                        }
                    }
                    _ => {}
                }
            }
            return Ok(None);
        }

        // Synchronous MFT path (including Microsoft H.264/HEVC DXVA/D3D11 decoders).
        let mut latest_sample: Option<MfSample> = None;
        let in_res = {
            let mft = self.mft.as_ref().ok_or("MFT already dropped")?;
            mft.process_input(0, sample_in)
        };
        match in_res {
            Ok(()) => {}
            Err(hr) if hr == MF_E_NOTACCEPTING && drain_all_sync => {
                latest_sample = self.drain_one_output(&mut on_stream_change)?;
                let mft = self.mft.as_ref().ok_or("MFT already dropped")?;
                mft.process_input(0, sample_in).map_err(|e| {
                    format!(
                        "Sync ProcessInput({}) retry failed: 0x{:08X}",
                        self.role_label, e as u32
                    )
                })?;
            }
            Err(hr) => {
                return Err(format!(
                    "Sync ProcessInput({}) failed: 0x{:08X}",
                    self.role_label, hr as u32
                ));
            }
        }

        let max_drains = if drain_all_sync { 4 } else { 1 };
        for _ in 0..max_drains {
            match self.drain_one_output(&mut on_stream_change)? {
                Some(s) => latest_sample = Some(s),
                None => break,
            }
        }
        Ok(latest_sample)
    }

    fn drain_one_output<F>(&mut self, on_stream_change: &mut F) -> Result<Option<MfSample>, String>
    where
        F: FnMut(&MfTransform) -> Result<StreamChangeAction, String>,
    {
        for _attempt in 0..3 {
            let caller_sample = if self.provides_samples {
                None
            } else {
                Some(MfSample::create_memory(self.output_buf_size)?)
            };
            let res = {
                let mft = self.mft.as_ref().ok_or("MFT already dropped")?;
                mft.process_output(caller_sample)
            };
            match res {
                Ok(sample) => return Ok(sample),
                Err(MF_E_TRANSFORM_NEED_MORE_INPUT) => return Ok(None),
                Err(MF_E_TRANSFORM_STREAM_CHANGE) => {
                    let action = {
                        let mft = self.mft.as_ref().ok_or("MFT already dropped")?;
                        on_stream_change(mft)?
                    };
                    let (force_provides, min_buf, retry) = match action {
                        StreamChangeAction::Done {
                            force_provides_samples,
                            min_buf_size,
                        } => (force_provides_samples, min_buf_size, false),
                        StreamChangeAction::Retry {
                            force_provides_samples,
                            min_buf_size,
                        } => (force_provides_samples, min_buf_size, true),
                    };
                    if let Some(mft) = self.mft.as_ref() {
                        if let Ok(info) = mft.get_output_stream_info(0) {
                            self.provides_samples = force_provides
                                || (info.dw_flags
                                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES
                                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))
                                    != 0;
                            self.output_buf_size = info.cb_size.max(min_buf);
                        }
                    }
                    if !retry {
                        return Ok(None);
                    }
                }
                Err(hr) => {
                    return Err(format!(
                        "IMFTransform::ProcessOutput({}) failed: 0x{:08X}",
                        self.role_label, hr as u32
                    ));
                }
            }
        }
        Ok(None)
    }
}

impl Drop for MfStreamPipeline {
    fn drop(&mut self) {
        if let Some(mft) = &self.mft {
            let _ = mft.process_message(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = mft.process_message(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
        self.event_gen = None;
        self.mft = None;
        self.activate.shutdown();
    }
}
