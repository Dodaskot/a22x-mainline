//! Two independent FIFOs. A callback records a frame exactly once, in memory.
use super::{client, worker, Binding, Error, Feedback};
use a22x_ims_worker::{
    link::{self, Reply},
    service::{Intent, Service},
    wire::Lines,
    Clock,
};
use client::{Delivery, Event, EventKind, Observation, ResultOf};

pub struct Channel {
    owner: Binding,
    pub client: client::State,
    pub service: Service<worker::Memory>,
    pub writes: usize,
    pub serial: u64,
}

/// Serialize the worker's own intents. The bit indicates legacy/public output.
fn frames(b: Binding, intents: Vec<Intent>) -> Vec<(bool, String)> {
    let mut records = vec![];
    for intent in intents {
        link::dispatch(b, intent, |is_public, line| {
            assert!(!line.contains(['\n', '\r']));
            records.push((is_public, line.to_owned()));
            Ok::<(), Error>(())
        })
        .unwrap();
    }
    records
}

impl Channel {
    pub fn registered(owner: Binding, public_first: bool) -> (Self, [Event; 2]) {
        let now = Clock::default();
        let mut v = Self {
            owner,
            client: client::State::new(owner, 0).unwrap(),
            service: Service::new(owner, now, worker::Memory::default()).unwrap(),
            writes: 0,
            serial: 0,
        };
        let ready = v
            .private(&format!(
                "{} {} ready 1",
                owner.slot.number(),
                owner.generation
            ))
            .unwrap();
        assert!(matches!(ready.kind, EventKind::Ready));
        v.service
            .sample(owner, now, worker::network(true, 1, 2))
            .unwrap();
        let mut events = vec![];
        v.service.tick(owner, now, &mut events).unwrap();
        let mut queue = frames(owner, events);
        for result in [worker::grant(600), ResultOf::Confirmed] {
            for (legacy, text) in queue {
                assert!(!legacy);
                let _ = v.private(&text).unwrap();
            }
            let ticket = v.service.registration().pending().unwrap();
            queue = v.route(Observation::Complete { ticket, result }).unwrap();
        }
        queue.sort_by_key(|(public, _)| *public != public_first);
        let mut published = None;
        for (is_public, text) in queue {
            let event = if is_public {
                v.public(&text)
            } else {
                v.private(&text)
            }
            .unwrap();
            if is_public {
                assert!(matches!(event.kind, EventKind::Registered));
                assert!(published.replace(event).is_none());
            }
        }
        assert!(v.service.registration().usable());
        assert!(v.client.registered());
        assert_eq!(v.client.epoch(), Some(1));
        (v, [ready, published.unwrap()])
    }

    pub fn private(&mut self, line: &str) -> Option<Event> {
        self.client.action(self.owner, 0, line).unwrap()
    }

    pub fn public(&mut self, line: &str) -> Option<Event> {
        self.client.legacy(self.owner, 0, line).unwrap()
    }

    fn route(&mut self, obs: Observation<'_>) -> Result<Vec<(bool, String)>, Error> {
        self.serial += 1;
        let mut wire = vec![];
        let written = self
            .client
            .observe(self.owner, self.serial, 0, obs, |bytes| {
                self.writes += 1;
                assert!(wire.is_empty() && bytes.ends_with(b"\n"));
                wire.extend_from_slice(bytes);
                Ok(bytes.len())
            })?;
        assert_eq!(written, Delivery::Written);
        let mut intents = vec![];
        let mut lines = Lines::default();
        let mut count = 0;
        // Real worker decoder. Fragment at every byte boundary.
        for byte in wire.as_chunks::<1>().0 {
            lines.feed(byte, |text| {
                count += 1;
                let reply = link::observe(&mut self.service, Clock::default(), text, &mut intents)?;
                assert!(matches!(reply, Reply::None));
                Ok(())
            })?;
        }
        assert_eq!(count, 1);
        assert!(!lines.is_partial());
        Ok(frames(self.owner, intents))
    }

    pub fn forward(&mut self, feedback: &Feedback) -> Result<(bool, String), Error> {
        let mut messages = self.route(feedback.as_observation())?;
        assert_eq!(messages.len(), 1);
        Ok(messages.pop().unwrap())
    }

    pub fn report(&mut self, feedback: &Feedback) -> Result<String, Error> {
        let (is_public, text) = self.forward(feedback)?;
        assert!(is_public);
        Ok(text)
    }
}
