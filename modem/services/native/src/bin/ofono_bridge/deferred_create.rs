//! A consumed Create ticket is the only entry to this transition. The
//! transport supplies observations, one Send serial and the signal sink.
use super::*;
use deferred::Ticket;
type Action<T> = std::result::Result<T, MethodErr>;

#[cfg(test)]
#[path = "../../../tests/deadline_pair/created.rs"]
pub(crate) mod fixture;

pub(crate) trait Port {
    fn now(&self) -> Instant;
    fn messages(&mut self) -> &mut Messages;
    fn current(&self, ticket: &Ticket, draft: Option<&ObjectPath>) -> Action<bool>;
    fn list(&mut self, modem: &ObjectPath) -> Action<Vec<ObjectPath>>;
    fn property(&mut self, draft: &ObjectPath, name: &str) -> Action<u32>;
    fn allocate(&mut self, radio: &ObjectPath) -> Action<ObjectPath>;
    fn submit(&mut self, ticket: &Ticket, draft: &ObjectPath) -> Action<u32>;
    fn added(&mut self, event: Message) -> Action<()>;
}

impl Port for Bridge<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn messages(&mut self) -> &mut Messages {
        &mut self.messages
    }
    fn current(&self, ticket: &Ticket, draft: Option<&ObjectPath>) -> Action<bool> {
        match draft {
            None => Ok(self.current_ticket(ticket, "sms")),
            Some(_) => Ok(self.check(ticket.key, "submit", draft)? == ticket.modem),
        }
    }
    fn list(&mut self, modem: &ObjectPath) -> Action<Vec<ObjectPath>> {
        self.drafts(modem)
    }
    fn property(&mut self, draft: &ObjectPath, name: &str) -> Action<u32> {
        let proxy = pinned::proxy(self.bus, self.peer.owner, draft);
        let (Variant(value),): (Variant<u32>,) = proxy
            .method_call(PROPS, "Get", (SMS, name))
            .map_err(remote)?;
        Ok(value)
    }
    fn allocate(&mut self, radio: &ObjectPath) -> Action<ObjectPath> {
        self.next_path(radio, "message_")
    }
    fn submit(&mut self, ticket: &Ticket, draft: &ObjectPath) -> Action<u32> {
        // The owner checks the deadline again after preparing Invoke.
        self.submit_draft(ticket.key, draft, ticket.deadline)
    }
    fn added(&mut self, event: Message) -> Action<()> {
        send(self.bus, event).map_err(|_| unavailable())
    }
}

fn in_time(io: &impl Port, ticket: &Ticket) -> Action<()> {
    if io.now() >= ticket.deadline {
        return Err(of_error(Error::Timeout));
    }
    Ok(())
}

fn recheck(io: &impl Port, ticket: &Ticket, draft: &ObjectPath) -> Action<()> {
    in_time(io, ticket)?;
    if !io.current(ticket, Some(draft))? {
        return Err(unavailable());
    }
    in_time(io, ticket)
}

pub(crate) fn submit_created(
    io: &mut impl Port,
    ticket: Ticket,
    before: &[ObjectPath],
    reply: &Message,
) -> Message {
    let result = (|| {
        ticket.validate(io.current(&ticket, None)?, reply, io.now())?;
        let draft = gate::draft_reply(reply).ok_or_else(unavailable)?;
        let queue = io.messages();
        if queue.pending.is_some()
            || queue.incoming.contains_key(&draft)
            || queue.seen.get(&draft) == Some(&ticket.key)
            || queue.terminal.iter().any(|t| t.draft == draft)
            || !fresh_draft(&draft, before, &io.list(&ticket.modem)?)
        {
            return Err(unavailable());
        }
        // List, State, PduType and the authority checks can each cross
        // the original Create deadline or observe a changed binding.
        recheck(io, &ticket, &draft)?;
        if io.property(&draft, "State")? != 0 {
            return Err(unavailable());
        }
        recheck(io, &ticket, &draft)?;
        if io.property(&draft, "PduType")? != 2 {
            return Err(unavailable());
        }
        recheck(io, &ticket, &draft)?;
        let path = io.allocate(&ticket.radio)?;
        in_time(io, &ticket)?;
        let serial = io.submit(&ticket, &draft)?;
        // Once submitted, a signal failure cannot permit a second Send.
        let deadline = io.now() + action_limit();
        io.messages().pending = Some(Pending {
            key: ticket.key,
            path: path.clone(),
            draft,
            radio: ticket.radio.clone(),
            serial: Some(serial),
            read: None,
            sending: false,
            deadline,
        });
        io.added(
            signal(&ticket.radio, OF_MSG, "MessageAdded")
                .append2(path.clone(), state_props("pending")),
        )?;
        Ok(Some(path))
    })();
    ticket.answer(result)
}
