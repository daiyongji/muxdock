//! Durable stages for a Run's first native input (ADR-0119).
//!
//! Evidence is supplied by trusted runtime observations, never inferred from a
//! successful write, elapsed delay, or a manager's model-generated assertions.

use serde::{Deserialize, Serialize};

use crate::manager::LedgerError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlStamp {
    /// Fresh for each live controller. Never reconstructed from a saved PID.
    pub controller_id: String,
    pub generation: u64,
}

impl ControlStamp {
    pub(crate) fn validate(&self) -> Result<(), LedgerError> {
        required(&self.controller_id)?;
        check(self.generation > 0, "invalid input control generation")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputPhase {
    Writing,
    Written,
    Consumed,
    Submitting,
    Submitted,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeInputState {
    pub control: ControlStamp,
    pub phase: InputPhase,
    pub readiness_evidence: String,
    pub consumption_evidence: Option<String>,
    pub uncertainty: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeInputEvent {
    Begin {
        control: ControlStamp,
        readiness_evidence: String,
    },
    Written {
        control: ControlStamp,
    },
    Consumed {
        control: ControlStamp,
        evidence: String,
    },
    BeginSubmit {
        control: ControlStamp,
    },
    Submitted {
        control: ControlStamp,
    },
    Uncertain {
        reason: String,
    },
}

impl NativeInputEvent {
    #[must_use]
    pub fn starts_write(&self) -> bool {
        matches!(self, Self::Begin { .. } | Self::BeginSubmit { .. })
    }
}

impl NativeInputState {
    pub(crate) fn begin(control: &ControlStamp, evidence: &str) -> Result<Self, LedgerError> {
        control.validate()?;
        required(evidence)?;
        Ok(Self {
            control: control.clone(),
            phase: InputPhase::Writing,
            readiness_evidence: evidence.to_owned(),
            consumption_evidence: None,
            uncertainty: None,
        })
    }

    pub(crate) fn apply(&mut self, event: &NativeInputEvent) -> Result<(), LedgerError> {
        if let NativeInputEvent::Uncertain { reason } = event {
            required(reason)?;
            check(
                self.phase != InputPhase::Uncertain,
                "input is already uncertain",
            )?;
            self.phase = InputPhase::Uncertain;
            self.uncertainty = Some(reason.clone());
            return Ok(());
        }
        let (control, expected, next) = match event {
            NativeInputEvent::Written { control } => {
                (control, InputPhase::Writing, InputPhase::Written)
            }
            NativeInputEvent::Consumed { control, evidence } => {
                required(evidence)?;
                (control, InputPhase::Written, InputPhase::Consumed)
            }
            NativeInputEvent::BeginSubmit { control } => {
                (control, InputPhase::Consumed, InputPhase::Submitting)
            }
            NativeInputEvent::Submitted { control } => {
                (control, InputPhase::Submitting, InputPhase::Submitted)
            }
            NativeInputEvent::Begin { .. } | NativeInputEvent::Uncertain { .. } => {
                return Err(LedgerError::Invalid("input cannot be restarted"));
            }
        };
        control.validate()?;
        check(
            control == &self.control,
            "input control identity changed; reconcile first",
        )?;
        check(
            self.phase == expected,
            "invalid native input transition; reconcile uncertain delivery",
        )?;
        if let NativeInputEvent::Consumed { evidence, .. } = event {
            self.consumption_evidence = Some(evidence.clone());
        }
        self.phase = next;
        Ok(())
    }
}

fn check(condition: bool, message: &'static str) -> Result<(), LedgerError> {
    if condition {
        Ok(())
    } else {
        Err(LedgerError::Invalid(message))
    }
}
fn required(value: &str) -> Result<(), LedgerError> {
    check(
        !value.trim().is_empty(),
        "native input evidence or identity is empty",
    )
}
