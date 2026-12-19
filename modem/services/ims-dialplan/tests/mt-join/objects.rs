//! The adapter supplies the verified generation and the original terminal target.
//! Neither event matching nor duplicate detection uses a caller's number.
use super::{client, Binding, Channel, Error};
use a22x_telephony::{
    backend::{CallState, Direction},
    subscription::{Line, LineState},
};
use a22x_voice_service::{
    ims::{Notice, NoticeKind},
    Backend, Gate, Id, Service, Update,
};
use client::{Event, EventKind};
use std::num::NonZeroU32;

pub const EPOCH: u64 = 13;
pub struct Objects {
    pub owner: Binding,
    pub b: Backend,
    pub voice: Service,
    pub wire: Channel,
}

pub fn gate() -> Gate {
    Gate {
        present: true,
        owns_bus_name: true,
        local_audio_ready: true,
        sec_floor: Some(1),
        ..Default::default()
    }
}

impl Objects {
    pub fn registered(owner: Binding, public_first: bool) -> Self {
        let (wire, events) = Channel::registered(owner, public_first);
        let mut voice = Service::new(false, false);
        voice.set_gate(gate());
        let mut b = Backend::new(NonZeroU32::new(9).unwrap());
        for slot in client::Slot::ALL {
            let line = Binding { slot, ..owner };
            b.update_line(Line {
                owner: line,
                state: LineState::Home,
            })
            .unwrap();
            voice.seed(line, 0).unwrap();
            voice.registration(line, true, false, false).unwrap();
        }
        b.drain().for_each(drop);
        let mut v = Self {
            owner,
            b,
            voice,
            wire,
        };
        for event in events {
            let u = v.deliver(event, None, EPOCH).unwrap();
            assert!(u.intent.is_none() && u.announce == [None, None]);
        }
        v.voice
            .refresh_worker(owner, EPOCH, true, true, true)
            .unwrap();
        v
    }

    pub fn deliver(
        &mut self,
        event: Event,
        target: Option<Id>,
        epoch: u64,
    ) -> Result<Update<'static>, Error> {
        self.deliver_as(self.owner, event, target, epoch)
    }

    pub fn deliver_as(
        &mut self,
        owner: Binding,
        event: Event,
        target: Option<Id>,
        epoch: u64,
    ) -> Result<Update<'static>, Error> {
        let kind = match event.kind {
            EventKind::Ready | EventKind::Registered => NoticeKind::Publish(event.kind),
            EventKind::Incoming(_) | EventKind::Ended(_) | EventKind::Active => {
                NoticeKind::Voice(event.kind)
            }
            _ => panic!("unexpected public notice"),
        };
        let note = Notice {
            binding: event.binding,
            serial: event.serial,
            operation: None,
            kind,
        };
        self.voice
            .observe_worker(&mut self.b, owner, 1, epoch, target, &note)
    }

    pub fn incoming(&mut self, event: Event, display: Option<&str>) -> Id {
        assert!(matches!(&event.kind, EventKind::Incoming(n) if n.as_deref() == display));
        assert!(event.serial.is_none());
        let update = self.deliver(event, None, EPOCH).unwrap();
        let [Some(id), None] = update.announce else {
            panic!("missing incoming publication")
        };
        assert!(update.automatic.is_none() && update.intent.is_none() && update.audio_changed);
        let object = self.b.object(id).unwrap();
        assert_eq!(object.owner, self.owner);
        assert!(object.direction == Direction::Incoming);
        assert!(object.number == display.unwrap_or_default());
        assert_eq!(
            self.voice.view(&self.b, self.owner, id).unwrap().state,
            CallState::Incoming
        );
        id
    }

    pub fn end(&mut self, event: Event, id: Id) {
        assert!(matches!(event.kind, EventKind::Ended(_)));
        let u = self.deliver(event, Some(id), EPOCH).unwrap();
        assert!(u.announce == [None, None] && u.intent.is_none());
        assert_eq!(
            self.voice.view(&self.b, self.owner, id).unwrap().state,
            CallState::Ended
        );
    }
}
