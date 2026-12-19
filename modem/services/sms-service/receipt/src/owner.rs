//! Admission for the explicitly injected secondary-only receipt fixture.
//! This is not a D18 inbox producer. An existing PerSim owner always wins.
//! No bus, current card or file can replace the independent source witness.

use super::{sms_uint, Result, Token};

/// Run, epoch and the card event, in that order.
pub type Key = [u64; 3];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Local,
    Settings,
    AutomaticCard,
    Other,
}

pub fn sms_settings(kind: Kind) -> bool {
    matches!(kind, Kind::Settings | Kind::AutomaticCard)
}

pub struct Card {
    pub kind: Kind,
    pub bus: Token,
    pub contact: Token,
    pub closed: bool,
    pub active_query: bool,
    /// Absent for any mistyped or malformed original key.
    pub selection: Option<Key>,
    pub ready: Option<Key>,
    pub spent: bool,
}

pub struct Controller {
    pub daemon: Token,
    pub flight: bool,
    pub awake: bool,
    pub line_type: Kind,
    pub interrupted: bool,
    pub dormant: bool,
    pub has_objects: bool,
    pub card: Option<Key>,
    pub probe: Option<Key>,
    pub candidate: Option<Key>,
    pub fence: Option<[u64; 2]>,
}

pub enum Owner<'a> {
    Direct(&'a Card),
    Automatic(&'a Controller, &'a Card),
    Other,
}

/// The caller checks progression using the original pair of observations.
/// The callback runs only after every identity check has succeeded.
pub fn sms_line<'a>(
    owner: Owner<'a>,
    daemon: &Token,
    bus: &Token,
    follows: impl FnOnce() -> bool,
) -> Option<&'a Card> {
    match owner {
        Owner::Direct(line) if matches!(line.kind, Kind::Local | Kind::Settings) => Some(line),
        Owner::Automatic(controller, line)
            if &controller.daemon == daemon
                && !controller.flight
                && controller.awake
                && line.kind == Kind::AutomaticCard
                && controller.line_type == Kind::AutomaticCard
                && &line.bus == bus
                && &line.contact == bus
                && !line.closed
                && !controller.interrupted
                && !controller.dormant
                && controller.has_objects =>
        {
            let key = controller.card?;
            (line.ready == Some(key)
                && controller.candidate == Some(key)
                && controller.fence == Some([key[0], key[1]])
                && controller.probe == Some(key)
                && follows())
            .then_some(line)
        }
        _ => None,
    }
}

/// A settings controller can spend one transition on the same run. A local
/// controller has only its initial anchor and never follows a later key.
pub fn sms_selected(line: &Card, key: Key, boundary: u64, bus: &Token) -> bool {
    if line.kind == Kind::Local {
        return line.selection == Some(key);
    }
    let Some(selection @ [run, epoch, first]) = line.selection else {
        return false;
    };
    sms_settings(line.kind)
        && !line.closed
        && &line.contact == bus
        && line.ready == Some(key)
        && selection.into_iter().all(|n| sms_uint(n, 1))
        && (key == selection
            || line.spent
                && key[0] == run
                && epoch.checked_add(1) == Some(key[1])
                && key[2] == boundary
                && boundary > first)
}

/// The caller provides a complete local dependency or no store at all. The
/// receipt verifier and the store retain responsibility for the actual cut.
pub trait Store {
    fn begin(&mut self) -> Result<()>;
    fn attach_secondary_only(&mut self) -> Result<bool>;
    fn refresh_running(&mut self) -> Result<bool>;
    fn owns_inbox(&self) -> bool;
    fn close(&mut self);
    fn shutdown(&mut self);
}

pub struct Admission {
    pub per_sim: bool,
    pub has_inbox: bool,
    pub pair_required: bool,
    pub has_generation: bool,
    pub owns_name: bool,
    pub bus_open: bool,
}

/// An exception or missing line before begin refuses without disturbing a
/// different store. After begin, every failure shuts down this store once.
pub fn attach_secondary_store(
    admission: &Admission,
    line: Option<&Card>,
    store: Option<&mut dyn Store>,
) -> bool {
    let (Some(line), Some(store)) = (line, store) else {
        return false;
    };
    if admission.per_sim
        || admission.has_inbox
        || admission.pair_required
        || admission.has_generation
        || !sms_settings(line.kind)
        || line.active_query
        || !admission.owns_name
        || !admission.bus_open
    {
        return false;
    }
    if store.begin().is_ok()
        && store.attach_secondary_only() == Ok(true)
        && store.refresh_running() == Ok(true)
    {
        return true;
    }
    if store.owns_inbox() {
        store.close();
    }
    store.shutdown();
    false
}
