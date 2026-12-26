//! What the modem says about the sound of the current IMS call: the codec it
//! confirmed and whether packets of the other side arrive (IMS-13, IMS-14).
use super::*;
use audio::policy::codec::{self, Hd};
use ims::client::MediaFlow;

#[derive(Clone, Copy, Default)]
pub(super) struct Sound {
    rate: Option<u16>,
    receiving: bool,
}
impl Sound {
    /// The first packet can be reported before the start is confirmed, but
    /// never before the start begins. Each change begins without packets.
    pub(super) fn flow(&mut self, flow: MediaFlow) {
        *self = match flow {
            MediaFlow::Running(rate) => Self { rate, ..*self },
            MediaFlow::Stopped | MediaFlow::Changing => Self::default(),
        }
    }
}

impl Service {
    /// The modem saw the first packet of this channel, or missed them for
    /// some seconds.
    pub fn receiving(&mut self, owner: Binding, on: bool) {
        let lane = &mut self.lanes[owner.slot as usize];
        if lane.generation == owner.generation && !lane.stopped {
            lane.sound.receiving = on;
        }
    }

    /// The channel belongs to the active call of its line. A held or waiting
    /// call has no sound, and a circuit call does not name its codec.
    fn sound(&self, b: &Backend, id: Id) -> Option<Sound> {
        let d = self.dialog.as_ref().filter(|d| d.owns(id))?;
        let closing = d.leg(id).is_some_and(|l| l.closing);
        let lane = self.lane(d.owner).ok()?;
        (!closing && phase(b, id) == Ok(Phase::Active)).then_some(lane.sound)
    }

    /// Sampling rate in Hz of the codec in use. None while it is unknown.
    pub fn audio_rate(&self, b: &Backend, id: Id) -> Option<u16> {
        self.sound(b, id)?.rate
    }

    /// Wideband sound really goes both ways. `sending` says that the voice
    /// helper of this phone carries the microphone to the modem.
    pub fn hd(&self, b: &Backend, id: Id, sending: bool) -> bool {
        self.sound(b, id).is_some_and(|s| {
            Hd {
                active: true,
                held: self.held_by_peer(b, id),
                codec: s.rate.and_then(|r| codec::from_clock(r.into())),
                rx: s.receiving,
                tx: sending,
            }
            .mark()
        })
    }
}
