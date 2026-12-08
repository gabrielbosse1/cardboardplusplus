//! "Listen for input" state machine.
//!
//! Pure: the UI feeds it every `PadState` and reads back a status. The hard
//! parts are all here so they can be tested without a controller:
//!
//! - idle drift never becomes a candidate (a stick resting at 3% is not a
//!   press), and a candidate must *stay* outside the noise floor;
//! - two inputs crossing together is ambiguous, so the session asks again
//!   instead of guessing (a thumb rolling off the stick onto the D-pad must
//!   never silently bind the wrong one);
//! - every session ends: assignment, rejection, ambiguity, or a timeout, so
//!   the button can never be left listening forever.

use serde::Serialize;

use super::schema::{AxisDirection, PadAxis, PadButton, PadInput, PadState};

/// Below this magnitude an axis is noise, not intent (2% of full travel).
pub const NOISE_FLOOR: f32 = 0.02;
/// A candidate must hold outside the noise floor this long to be reported.
pub const HOLD_US: u64 = 120_000;
/// A session that hears nothing ends here.
pub const TIMEOUT_US: u64 = 8_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ListenStatus {
    /// Waiting for a meaningful input.
    Waiting,
    /// One candidate is being confirmed (held, not yet assigned).
    Candidate { input: PadInput, target: usize },
    /// The candidate is already bound to another row; the caller must confirm.
    AlreadyBound { input: PadInput, target: usize, owner: usize },
    /// Two or more inputs appeared together; the user must repeat.
    Ambiguous { candidates: u8, target: usize },
    /// Nothing was heard within the timeout.
    TimedOut { target: usize },
    /// The device went away mid-session.
    DeviceLost { target: usize },
    /// Consumed by the caller; the session is finished.
    Assigned { input: PadInput, target: usize },
}

impl ListenStatus {
    /// True once the session can no longer change its mind without a new start.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ListenStatus::TimedOut { .. }
                | ListenStatus::DeviceLost { .. }
                | ListenStatus::Assigned { .. }
        )
    }
}

#[derive(Debug, Clone)]
pub struct ListenSession {
    target: usize,
    /// Reports an input that is already bound elsewhere, instead of assigning.
    block_bound: bool,
    started_us: u64,
    last_valid_us: u64,
    /// Inputs above the floor when the session started, so a held button is
    /// not reported as a new press. They must all return to rest first.
    latched: Vec<PadInput>,
    first_seen: Option<(PadInput, u64)>,
    status: ListenStatus,
    finished: bool,
}

impl ListenSession {
    /// `baseline` is the state at the moment listening started; anything
    /// already active there is ignored until it is released.
    pub fn start(target: usize, baseline: &PadState, now_us: u64, block_bound: bool) -> ListenSession {
        ListenSession {
            target,
            block_bound,
            started_us: now_us,
            last_valid_us: now_us,
            latched: active_candidates(baseline).into_iter().map(|(i, _)| i).collect(),
            first_seen: None,
            status: ListenStatus::Waiting,
            finished: false,
        }
    }

    pub fn target(&self) -> usize {
        self.target
    }

    pub fn status(&self) -> &ListenStatus {
        &self.status
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Feeds one sample. Returns the current status; the caller displays it and
    /// may call [`ListenSession::accept`] / [`ListenSession::cancel`].
    ///
    /// `owner` reports which row (if any) already holds a candidate input.
    pub fn update<F>(&mut self, state: &PadState, now_us: u64, owner: F) -> ListenStatus
    where
        F: Fn(PadInput) -> Option<usize>,
    {
        if self.finished {
            return self.status.clone();
        }
        if now_us.saturating_sub(self.started_us) >= TIMEOUT_US {
            return self.finish(ListenStatus::TimedOut { target: self.target });
        }
        if !state.connected {
            return self.finish(ListenStatus::DeviceLost { target: self.target });
        }
        if !state.valid {
            // An invalid sample is not a disconnect: keep waiting, but do not
            // let its zeroed levels look like a release.
            return self.status.clone();
        }
        self.last_valid_us = now_us;

        let active = active_candidates(state);
        // Release the baseline: an input held when listening began only
        // becomes a candidate after it has gone quiet.
        self.latched.retain(|input| {
            active
                .iter()
                .any(|(candidate, _)| same_input(*candidate, *input))
        });
        let candidates: Vec<(PadInput, f32)> = active
            .into_iter()
            .filter(|(input, _)| !self.latched.iter().any(|l| same_input(*l, *input)))
            .collect();

        if candidates.is_empty() {
            // Everything released: forget the pending candidate so the next
            // press is a fresh one.
            if matches!(self.status, ListenStatus::Candidate { .. } | ListenStatus::Ambiguous { .. }) {
                self.status = ListenStatus::Waiting;
            }
            self.first_seen = None;
            return self.status.clone();
        }

        if conflicting(&candidates) {
            // Two inputs of the same kind down at once (two buttons, two
            // axes). Stay listening so the next single press still works.
            let count = candidates.len().min(u8::MAX as usize) as u8;
            self.status = ListenStatus::Ambiguous {
                candidates: count.max(2),
                target: self.target,
            };
            self.first_seen = None;
            return self.status.clone();
        }
        let candidate = candidates[0].0;

        let entry = self.first_seen.get_or_insert((candidate, now_us));
        if !same_input(entry.0, candidate) {
            // A different input took over; restart the hold timer so a quick
            // roll between two inputs cannot confirm the wrong one.
            *entry = (candidate, now_us);
            return self.status.clone();
        }
        if now_us.saturating_sub(entry.1) < HOLD_US {
            return self.status.clone();
        }
        if self.block_bound {
            if let Some(owner) = owner(candidate) {
                self.status = ListenStatus::AlreadyBound {
                    input: candidate,
                    target: self.target,
                    owner,
                };
                return self.status.clone();
            }
        }
        self.status = ListenStatus::Candidate {
            input: candidate,
            target: self.target,
        };
        self.status.clone()
    }

    /// Confirms the pending candidate (the UI's "assign" action).
    pub fn accept(&mut self) -> ListenStatus {
        match &self.status {
            ListenStatus::Candidate { input, target } => {
                let done = ListenStatus::Assigned {
                    input: *input,
                    target: *target,
                };
                self.finish(done)
            }
            other => other.clone(),
        }
    }

    /// Ends the session without assigning.
    pub fn cancel(&mut self) -> ListenStatus {
        self.finished = true;
        self.status = ListenStatus::Waiting;
        self.status.clone()
    }

    /// True when the session has stopped hearing from the device for longer
    /// than the wire timeout; the caller ends it so two sessions cannot run.
    pub fn is_stale(&self, now_us: u64) -> bool {
        now_us.saturating_sub(self.last_valid_us) > super::LISTEN_STALE_US
    }

    fn finish(&mut self, status: ListenStatus) -> ListenStatus {
        self.finished = true;
        self.status = status.clone();
        status
    }
}

fn same_input(a: PadInput, b: PadInput) -> bool {
    match (a, b) {
        (PadInput::Axis(a, _), PadInput::Axis(b, _)) => a == b,
        (PadInput::Button(a), PadInput::Button(b)) => a == b,
        (PadInput::None, PadInput::None) => true,
        _ => false,
    }
}

/// Inputs currently above the noise floor, buttons first.
fn active_candidates(state: &PadState) -> Vec<(PadInput, f32)> {
    let mut out = Vec::new();
    if !state.valid {
        return out;
    }
    for button in PadButton::ALL {
        if state.button(button) {
            out.push((PadInput::Button(button), 1.0));
        }
    }
    let mut axes: Vec<(PadInput, f32)> = Vec::new();
    for axis in PadAxis::ALL {
        let v = state.axes[axis as usize];
        if v.abs() > NOISE_FLOOR {
            axes.push((PadInput::Axis(axis, AxisDirection::Positive), v));
        }
    }
    // Only the strongest axis counts as a candidate: a stick pushed diagonally
    // must report one input, not two.
    axes.sort_by(|a, b| b.1.abs().partial_cmp(&a.1.abs()).unwrap_or(std::cmp::Ordering::Equal));
    if let Some(top) = axes.first() {
        out.push(*top);
    }
    out
}

/// A button plus any axis is one deliberate press: the axis is usually the
/// finger resting on a stick while the button is pressed. Only two *independent*
/// strong inputs of the same kind are ambiguous.
/// True when two inputs of the same kind are down together, which is the only
/// case the user cannot resolve by pressing one thing. One button plus one axis
/// is a normal grip, and a stick's two axes are already collapsed to the
/// strongest one by [`active_candidates`].
fn conflicting(candidates: &[(PadInput, f32)]) -> bool {
    match candidates {
        [] | [_] => false,
        [first, second, ..] => matches!(
            (first.0, second.0),
            (PadInput::Button(_), PadInput::Button(_)) | (PadInput::Axis(..), PadInput::Axis(..))
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::schema::PadSource;

    fn state(buttons: u32, pairs: &[(PadAxis, f32)]) -> PadState {
        let mut axes = [0.0; super::super::schema::PAD_AXIS_COUNT];
        for (axis, v) in pairs {
            axes[*axis as usize] = *v;
        }
        PadState::build(PadSource::Pc, 1, 0, buttons, axes, None, true, true)
    }

    fn none(_: PadInput) -> Option<usize> {
        None
    }

    #[test]
    fn idle_drift_never_becomes_a_candidate() {
        let idle = state(0, &[(PadAxis::LeftX, 0.015), (PadAxis::LeftY, -0.01)]);
        let mut session = ListenSession::start(2, &idle, 0, true);
        for t in 0..10 {
            let status = session.update(&state(0, &[(PadAxis::LeftX, 0.019)]), t * 100_000, none);
            assert_eq!(status, ListenStatus::Waiting);
        }
        assert!(!session.is_finished());
    }

    #[test]
    fn a_button_press_confirms_after_the_hold_window() {
        let mut session = ListenSession::start(2, &state(0, &[]), 0, true);
        let press = state(1 << PadButton::X as u32, &[]);
        assert_eq!(session.update(&press, 1_000, none), ListenStatus::Waiting);
        assert_eq!(session.update(&press, 50_000, none), ListenStatus::Waiting);
        let status = session.update(&press, HOLD_US + 2_000, none);
        assert_eq!(
            status,
            ListenStatus::Candidate {
                input: PadInput::Button(PadButton::X),
                target: 2
            }
        );
        let assigned = session.accept();
        assert_eq!(
            assigned,
            ListenStatus::Assigned {
                input: PadInput::Button(PadButton::X),
                target: 2
            }
        );
        assert!(session.is_finished());
    }

    #[test]
    fn an_input_held_when_listening_began_is_ignored_until_released() {
        let held = state(1 << PadButton::A as u32, &[]);
        let mut session = ListenSession::start(5, &held, 0, true);
        // Still held: no candidate, however long we wait.
        assert_eq!(session.update(&held, 500_000, none), ListenStatus::Waiting);
        // Released, then a different button: that one is reported.
        assert_eq!(session.update(&state(0, &[]), 600_000, none), ListenStatus::Waiting);
        let press = state(1 << PadButton::B as u32, &[]);
        session.update(&press, 700_000, none);
        let status = session.update(&press, 900_000, none);
        assert!(matches!(status, ListenStatus::Candidate { input: PadInput::Button(PadButton::B), .. }));
    }

    #[test]
    fn two_buttons_together_are_ambiguous_and_the_session_keeps_listening() {
        let mut session = ListenSession::start(3, &state(0, &[]), 0, true);
        let both = state((1 << PadButton::A as u32) | (1 << PadButton::B as u32), &[]);
        let status = session.update(&both, 10_000, none);
        assert!(matches!(status, ListenStatus::Ambiguous { .. }), "got {status:?}");
        assert!(!session.is_finished(), "ambiguity does not end the session");
        // Both released, then a single clean press is accepted.
        session.update(&state(0, &[]), 200_000, none);
        let one = state(1 << PadButton::A as u32, &[]);
        session.update(&one, 300_000, none);
        let status = session.update(&one, 500_000, none);
        assert_eq!(
            status,
            ListenStatus::Candidate {
                input: PadInput::Button(PadButton::A),
                target: 3
            }
        );
    }

    #[test]
    fn a_button_with_a_resting_stick_is_not_ambiguous() {
        let mut session = ListenSession::start(0, &state(0, &[]), 0, true);
        let press = state(1 << PadButton::Y as u32, &[(PadAxis::LeftX, 0.3)]);
        session.update(&press, 10_000, none);
        let status = session.update(&press, 200_000, none);
        assert!(matches!(status, ListenStatus::Candidate { input: PadInput::Button(PadButton::Y), .. }));
    }

    #[test]
    fn a_large_axis_travel_alone_is_a_candidate() {
        let mut session = ListenSession::start(19, &state(0, &[]), 0, true);
        let pushed = state(0, &[(PadAxis::RightTrigger, 0.8)]);
        session.update(&pushed, 10_000, none);
        let status = session.update(&pushed, 200_000, none);
        assert_eq!(
            status,
            ListenStatus::Candidate {
                input: PadInput::Axis(PadAxis::RightTrigger, AxisDirection::Positive),
                target: 19
            }
        );
    }

    #[test]
    fn switching_candidate_restarts_the_hold_timer() {
        let mut session = ListenSession::start(0, &state(0, &[]), 0, true);
        let a = state(1 << PadButton::A as u32, &[]);
        session.update(&a, 0, none);
        let b = state(1 << PadButton::B as u32, &[]);
        session.update(&b, 100_000, none);
        // Only 100 ms after the switch: not yet confirmed.
        assert_eq!(session.update(&b, 190_000, none), ListenStatus::Waiting);
        let status = session.update(&b, 240_000, none);
        assert!(matches!(status, ListenStatus::Candidate { input: PadInput::Button(PadButton::B), .. }));
    }

    #[test]
    fn an_already_bound_input_is_reported_with_its_owner() {
        let mut session = ListenSession::start(4, &state(0, &[]), 0, true);
        let press = state(1 << PadButton::A as u32, &[]);
        session.update(&press, 0, none);
        let status = session.update(&press, 200_000, |input| {
            if input == PadInput::Button(PadButton::A) {
                Some(2)
            } else {
                None
            }
        });
        assert_eq!(
            status,
            ListenStatus::AlreadyBound {
                input: PadInput::Button(PadButton::A),
                target: 4,
                owner: 2
            }
        );
        // Accepting an AlreadyBound status does not assign it silently.
        assert!(matches!(session.accept(), ListenStatus::AlreadyBound { .. }));
    }

    #[test]
    fn the_session_times_out_instead_of_hanging() {
        let mut session = ListenSession::start(1, &state(0, &[]), 0, true);
        let status = session.update(&state(0, &[]), TIMEOUT_US, none);
        assert_eq!(status, ListenStatus::TimedOut { target: 1 });
        assert!(session.is_finished());
        // A finished session ignores further input.
        let press = state(1 << PadButton::A as u32, &[]);
        assert!(matches!(session.update(&press, TIMEOUT_US + 1_000, none), ListenStatus::TimedOut { .. }));
    }

    #[test]
    fn a_disconnect_ends_the_session_without_a_wrong_binding() {
        let mut session = ListenSession::start(1, &state(0, &[]), 0, true);
        let gone = PadState::build(PadSource::Pc, 1, 0, 0, [0.0; super::super::schema::PAD_AXIS_COUNT], None, false, false);
        assert_eq!(session.update(&gone, 10_000, none), ListenStatus::DeviceLost { target: 1 });
        assert!(session.is_finished());
    }

    #[test]
    fn an_invalid_sample_is_not_treated_as_a_release() {
        let held = state(1 << PadButton::A as u32, &[]);
        let mut session = ListenSession::start(1, &state(0, &[]), 0, true);
        session.update(&held, 0, none);
        let invalid = PadState::build(PadSource::Pc, 1, 0, 0, [0.0; super::super::schema::PAD_AXIS_COUNT], None, true, false);
        assert_eq!(session.update(&invalid, 50_000, none), ListenStatus::Waiting);
        // The hold timer kept running through the invalid sample.
        let status = session.update(&held, HOLD_US + 1_000, none);
        assert!(matches!(status, ListenStatus::Candidate { .. }));
    }

    #[test]
    fn cancel_ends_the_session_cleanly() {
        let mut session = ListenSession::start(1, &state(0, &[]), 0, true);
        session.cancel();
        assert!(session.is_finished());
        assert!(!matches!(session.status(), ListenStatus::Assigned { .. }));
    }

    #[test]
    fn staleness_is_reported_for_a_silent_device() {
        let mut session = ListenSession::start(1, &state(0, &[]), 0, false);
        session.update(&state(0, &[]), 10_000, none);
        assert!(!session.is_stale(10_000 + super::super::LISTEN_STALE_US));
        assert!(session.is_stale(10_000 + super::super::LISTEN_STALE_US + 1));
    }
}
