//! One more outgoing call next to the established call of the same line.
//! The IMS group owner drives it: no ticket exists, because the ticket fence
//! belongs to the only voice transaction of the shared backend.
use super::{
    Backend, Binding, CallState, Change, Direction, Error, Id, Object, Reason, SmsOptions, State,
    MAX_OBJECTS,
};

impl Backend {
    /// The other call stays as it is. A draft reserves nothing on the network.
    pub fn second_draft(&mut self, owner: Binding, number: String) -> Result<Id, Error> {
        self.lines.require(owner)?;
        if self.unresolved().is_some() {
            return Err(Error::InProgress);
        }
        let digits = number.strip_prefix('+').unwrap_or(&number);
        if !(1..=80).contains(&digits.len())
            || !digits
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'*' | b'#'))
        {
            return Err(Error::InvalidArgs);
        }
        let mut live = self
            .objects()
            .filter(|o| matches!(o.state, State::Call(s, _) if s != CallState::Ended));
        let established = live.next().is_some_and(|o| {
            o.owner == owner
                && matches!(o.state, State::Call(CallState::Active | CallState::Held, _))
        });
        let more = live.next().is_some();
        drop(live);
        if !established || more {
            return Err(Error::InProgress);
        }
        self.reserve(1)?;
        if self.objects.len() >= MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        self.next = self.next.checked_add(1).ok_or(Error::TooMany)?;
        let id = Id((u64::from(self.incarnation.get()) << 32) | u64::from(self.next));
        let direction = Direction::Outgoing;
        let state = State::Call(CallState::Draft, Reason::None);
        self.objects.insert(
            id,
            Object {
                id,
                owner,
                direction,
                number,
                text: None,
                sms_options: SmsOptions::default(),
                sms_reference: None,
                delivery_status: None,
                sms_class: None,
                sms_replace: None,
                sms_report: false,
                state,
            },
        );
        self.changes.push(Change::Added {
            id,
            owner,
            direction,
            state,
        });
        Ok(id)
    }

    /// The group owner handed the dial over. From here only its own reports
    /// change the call.
    pub fn second_started(&mut self, owner: Binding, id: Id) -> Result<(), Error> {
        let object = self.object(id)?;
        if object.owner != owner || self.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        if object.direction != Direction::Outgoing
            || object.state != State::Call(CallState::Draft, Reason::None)
        {
            return Err(Error::WrongState);
        }
        self.change(id, State::Call(CallState::Dialing, Reason::Started))
    }
}
