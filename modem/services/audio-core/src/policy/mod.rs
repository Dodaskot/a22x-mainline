//! Call-sound policy: headset button, auto-answer, call cues, ring plan.
//!
//! Pure decisions, no I/O and no clock of its own. Every identity is generic
//! (`T: Copy + Eq`), so the caller binds it to its own call id, and nothing here
//! knows a slot, an operator or a card. A decision names its target, and the
//! caller re-checks the target on the current line before acting on the network.
pub mod autoanswer;
pub mod button;
pub mod codec;
pub mod cues;
pub mod devices;
pub mod ring;

/// What the caller currently sees. At most one call per role, as for the
/// Samsung telecom manager: `ringing`, the `active` call and the `held` call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Queue<T> {
    pub ringing: Option<T>,
    pub active: Option<T>,
    pub held: Option<T>,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self {
            ringing: None,
            active: None,
            held: None,
        }
    }
}
