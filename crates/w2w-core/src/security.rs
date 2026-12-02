use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use w2w_proto::{ControlMessage, Platform, LOCAL_CAPABILITIES};

use crate::error::CoreError;

/// Pending remote assistance request awaiting explicit physical confirmation by the host user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingConsentRequest {
    pub session_id: String,
    pub controller_name: String,
    pub controller_platform: Platform,
    pub sas_code: String,
    pub requested_at_ms: u64,
}

/// Lifecycle state of the host connection confirmation guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsentState {
    /// Default state: host is not listening and rejects media/input operations.
    Idle,
    /// Host user opened a temporary session and is waiting for an incoming AuthRequest.
    ListeningForRequest,
    /// An AuthRequest arrived; host UI prompts the user with peer name and 4-digit SAS code.
    AwaitingUserConfirm { request: PendingConsentRequest },
    /// Local user confirmed the matching session_id and 4-digit SAS code.
    Approved {
        session_id: String,
        controller_name: String,
        sas_code: String,
    },
    /// Local user declined the request.
    Rejected { reason: String },
    /// Session ended; sockets and streams are closed.
    Disconnected { reason: String },
}

/// Host session authorization state machine.
///
/// Guarantees:
/// 1. Starts in [`ConsentState::Idle`] — on-demand listening only.
/// 2. Transitions to [`ConsentState::Approved`] only after an incoming
///    [`PendingConsentRequest`] is confirmed via [`HostConsentGuard::confirm_by_local_user`]
///    with matching `session_id` and 4-digit `sas_code`.
/// 3. Media frame emission (`authorize_media_send`) and input injection (`authorize_input_event`)
///    are only permitted while in [`ConsentState::Approved`].
#[derive(Debug)]
pub struct HostConsentGuard {
    state: ConsentState,
    authorized_fast: Arc<AtomicBool>,
}

impl Clone for HostConsentGuard {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            authorized_fast: Arc::new(AtomicBool::new(self.can_send_media())),
        }
    }
}

impl Default for HostConsentGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl HostConsentGuard {
    /// Construct a new guard in [`ConsentState::Idle`].
    pub fn new() -> Self {
        Self {
            state: ConsentState::Idle,
            authorized_fast: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Lock-free authorization check for hot-path 1000Hz Gaming Mode input injection.
    pub fn is_authorized_fast(&self) -> bool {
        self.authorized_fast.load(Ordering::Acquire)
    }

    /// Returns a shared handle to the lock-free authorization atomic updated on every state change.
    pub fn authorized_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.authorized_fast)
    }

    /// Inspect current consent state.
    pub fn state(&self) -> &ConsentState {
        &self.state
    }

    /// True if host user armed on-demand listening (or is awaiting confirmation).
    pub fn is_listening(&self) -> bool {
        matches!(
            self.state,
            ConsentState::ListeningForRequest | ConsentState::AwaitingUserConfirm { .. }
        )
    }

    /// True ONLY after local user explicitly confirmed the current session.
    pub fn can_send_media(&self) -> bool {
        matches!(self.state, ConsentState::Approved { .. })
    }

    /// True ONLY after local user explicitly confirmed the current session.
    pub fn can_inject_input(&self) -> bool {
        matches!(self.state, ConsentState::Approved { .. })
    }

    /// Local user explicitly clicks "Start Host / Allow Assistance".
    pub fn arm_listening(&mut self) -> Result<(), CoreError> {
        match self.state {
            ConsentState::Idle
            | ConsentState::Rejected { .. }
            | ConsentState::Disconnected { .. } => {
                self.state = ConsentState::ListeningForRequest;
                self.authorized_fast.store(false, Ordering::Release);
                Ok(())
            }
            ConsentState::ListeningForRequest => Ok(()),
            _ => Err(CoreError::ConsentViolation(
                "cannot arm listening while a session or confirmation is active".into(),
            )),
        }
    }

    /// Register an incoming remote [`ControlMessage::AuthRequest`] while listening.
    /// Never approves the session — moves to [`ConsentState::AwaitingUserConfirm`].
    pub fn submit_remote_request(
        &mut self,
        session_id: impl Into<String>,
        controller_name: impl Into<String>,
        controller_platform: Platform,
        sas_code: impl Into<String>,
    ) -> Result<PendingConsentRequest, CoreError> {
        if !matches!(self.state, ConsentState::ListeningForRequest) {
            return Err(CoreError::ConsentViolation(
                "host is not armed for incoming assistance requests".into(),
            ));
        }

        let session_id = session_id.into();
        let controller_name = controller_name.into();
        let sas_code = sas_code.into();

        if session_id.trim().is_empty() || controller_name.trim().is_empty() {
            return Err(CoreError::ConsentViolation(
                "session_id and controller_name must be non-empty".into(),
            ));
        }
        if sas_code.len() != 4 || !sas_code.chars().all(|c| c.is_ascii_digit()) {
            return Err(CoreError::ConsentViolation(
                "SAS code must be exactly 4 digits".into(),
            ));
        }

        let requested_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let request = PendingConsentRequest {
            session_id,
            controller_name,
            controller_platform,
            sas_code,
            requested_at_ms,
        };
        self.state = ConsentState::AwaitingUserConfirm {
            request: request.clone(),
        };
        self.authorized_fast.store(false, Ordering::Release);
        Ok(request)
    }

    /// Local host user physically clicks "Allow" after verifying the 4-digit SAS code.
    /// Returns the [`ControlMessage::AuthDecision`] to transmit back to the controller.
    pub fn confirm_by_local_user(
        &mut self,
        session_id: &str,
        sas_code: &str,
    ) -> Result<ControlMessage, CoreError> {
        let pending = match &self.state {
            ConsentState::AwaitingUserConfirm { request } => request.clone(),
            _ => {
                return Err(CoreError::ConsentViolation(
                    "no pending assistance request to confirm".into(),
                ));
            }
        };

        if pending.session_id != session_id || pending.sas_code != sas_code {
            return Err(CoreError::ConsentViolation(
                "session_id or 4-digit SAS verification code mismatch".into(),
            ));
        }

        self.state = ConsentState::Approved {
            session_id: pending.session_id,
            controller_name: pending.controller_name,
            sas_code: pending.sas_code,
        };
        self.authorized_fast.store(true, Ordering::Release);

        Ok(ControlMessage::AuthDecision {
            accepted: true,
            reason: None,
            caps: LOCAL_CAPABILITIES,
        })
    }

    /// Local host user clicks "Reject" on the confirmation prompt.
    pub fn reject_by_local_user(&mut self, reason: impl Into<String>) -> ControlMessage {
        let reason_str = reason.into();
        self.state = ConsentState::Rejected {
            reason: reason_str.clone(),
        };
        self.authorized_fast.store(false, Ordering::Release);
        ControlMessage::AuthDecision {
            accepted: false,
            reason: Some(reason_str),
            caps: LOCAL_CAPABILITIES,
        }
    }

    /// Immediately revoke authorization (triggered by red "Disconnect Now" button or peer close).
    pub fn disconnect(&mut self, reason: impl Into<String>) {
        self.state = ConsentState::Disconnected {
            reason: reason.into(),
        };
        self.authorized_fast.store(false, Ordering::Release);
    }

    /// Return guard back to [`ConsentState::Idle`] after sockets are closed.
    pub fn reset_to_idle(&mut self) {
        self.state = ConsentState::Idle;
        self.authorized_fast.store(false, Ordering::Release);
    }

    /// Gatekeeper called before encoding/transmitting any screen frame.
    pub fn authorize_media_send(&self) -> Result<(), CoreError> {
        if self.can_send_media() {
            Ok(())
        } else {
            Err(CoreError::ConsentViolation(
                "screen sharing blocked: local user confirmation required".into(),
            ))
        }
    }

    /// Gatekeeper called before executing any remote control message on the host OS.
    pub fn authorize_input_event(&self, msg: &ControlMessage) -> Result<(), CoreError> {
        if !msg.is_input_injection() {
            return Ok(());
        }
        if self.can_inject_input() {
            Ok(())
        } else {
            Err(CoreError::ConsentViolation(
                "input injection blocked: local user confirmation required".into(),
            ))
        }
    }
}
