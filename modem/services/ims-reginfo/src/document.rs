//! Transactional reducer for the registration and contact rows in RFC 3680.
//! Ignore extensions by namespace and depth, but still validate the entire XML.
use crate::{
    uri::{Miss, Parts},
    xml::{self, Element, Event},
    BindingDetail as Detail, BindingEvent, RegInfo, MAX_BYTES, MAX_ROWS,
};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

const NS: &str = "urn:ietf:params:xml:ns:reginfo";

// Partial documents copy the set of handles, never all prior identifier bytes.
type Id = Arc<str>;
pub(super) type Rows = HashSet<(Id, Id)>;

pub(super) struct Update {
    pub version: u32,
    pub partial: bool,
    pub rows: Rows,
    pub matched: bool,
    pub unanimous: Option<BindingEvent>,
    pub missing: Detail,
    pub profile: Option<String>,
}

fn decimal(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

fn header(element: &Element<'_>) -> Option<(u32, bool)> {
    if element.namespace != Some(NS) || element.name != "reginfo" {
        return None;
    }
    let version = element.attr("version")?;
    if !decimal(version, 10) {
        return None;
    }
    let partial = match element.attr("state")? {
        "full" => false,
        "partial" => true,
        _ => return None,
    };
    Some((version.parse().ok()?, partial))
}

fn unique_id(element: &Element<'_>, used: &mut HashSet<Id>) -> Result<Id, ()> {
    let value = element.attr("id").ok_or(())?;
    if value.is_empty() || value.chars().count() > 256 {
        return Err(());
    }
    let id = Id::from(value);
    used.insert(id.clone()).then_some(id).ok_or(())
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Init,
    Active,
    Terminated,
}

struct Registration {
    id: Id,
    state: State,
}

struct Contact {
    id: Id,
    // Only the active variants and the three explicit network events can
    // authorize binding observations. Other terminations still affect rows.
    event: Option<BindingEvent>,
    uri: Option<String>,
    reading_uri: bool,
}

impl Contact {
    fn new(element: &Element<'_>, used: &mut HashSet<Id>, state: State) -> Result<Self, ()> {
        let id = unique_id(element, used)?;
        let event = match (element.attr("state"), element.attr("event")) {
            (Some("active"), Some(event)) if state == State::Active => match event {
                "registered" | "created" | "refreshed" => Some(BindingEvent::Active),
                "shortened" if element.attr("expires").is_some_and(|s| decimal(s, 20)) => {
                    Some(BindingEvent::Active)
                }
                _ => return Err(()),
            },
            (Some("terminated"), Some(event)) => match event {
                "expired" => None,
                "probation" if element.attr("retry-after").is_some_and(|s| decimal(s, 20)) => None,
                "deactivated" => Some(BindingEvent::Deactivated),
                "rejected" => Some(BindingEvent::Rejected),
                "unregistered" => Some(BindingEvent::Unregistered),
                _ => return Err(()),
            },
            _ => return Err(()),
        };
        Ok(Self {
            id,
            event: if state == State::Init { None } else { event },
            uri: None,
            reading_uri: false,
        })
    }
}

fn note(slot: &mut Option<Detail>, value: Detail, mixed: Detail) {
    *slot = Some(if slot.is_some_and(|old| old != value) {
        mixed
    } else {
        value
    });
}

type Shapes = BTreeSet<&'static str>;

fn labels(shapes: &Shapes) -> String {
    if shapes.is_empty() {
        "none".into()
    } else {
        shapes.iter().copied().collect::<Vec<_>>().join("+")
    }
}

#[derive(Default)]
struct Builder {
    rows: Rows,
    registration_ids: HashSet<Id>,
    contact_ids: HashSet<Id>,
    own_seen: bool,
    registration: Option<Registration>,
    contact: Option<Contact>,
    aor_miss: Option<Detail>,
    uri_miss: Option<Detail>,
    active_shapes: Shapes,
    ended_shapes: Shapes,
    matched: bool,
    unanimous: Option<BindingEvent>,
}

impl Builder {
    fn start_registration(&mut self, element: &Element<'_>, aor: &Parts<'_>) -> Result<(), ()> {
        let id = unique_id(element, &mut self.registration_ids)?;
        let state = match element.attr("state") {
            Some("init") => State::Init,
            Some("active") => State::Active,
            Some("terminated") => State::Terminated,
            _ => return Err(()),
        };
        let value = element.attr("aor").filter(|s| !s.is_empty()).ok_or(())?;
        if let Some(miss) = aor.mismatch(value) {
            let reason = match miss {
                Miss::Format => Detail::AorFormat,
                Miss::Params(_) => Detail::AorParams,
                _ => Detail::AorOther,
            };
            note(&mut self.aor_miss, reason, Detail::AorMixed);
        } else {
            if self.own_seen {
                return Err(());
            }
            self.own_seen = true;
            self.registration = Some(Registration { id, state });
        }
        Ok(())
    }

    fn finish_contact(&mut self, entry: Contact, expected: &Parts<'_>) -> Result<(), ()> {
        let uri = entry
            .uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(())?;
        let key = (self.registration.as_ref().ok_or(())?.id.clone(), entry.id);
        let active = entry.event == Some(BindingEvent::Active);
        if let Some(miss) = expected.mismatch(uri) {
            // An existing (registration, contact) cannot silently change URI.
            if self.rows.contains(&key) {
                return Err(());
            }
            let shapes = if active {
                &mut self.active_shapes
            } else {
                &mut self.ended_shapes
            };
            shapes.insert(miss.shape());
            let reason = match miss {
                Miss::Format => Detail::UriFormat,
                Miss::Params(_) => Detail::UriParams,
                Miss::Port(_) => Detail::UriPort,
                Miss::Other => Detail::UriOther,
            };
            note(&mut self.uri_miss, reason, Detail::UriMixed);
            return Ok(());
        }
        if !self.matched {
            self.unanimous = entry.event;
        } else if self.unanimous != entry.event {
            self.unanimous = None;
        }
        self.matched = true;
        if active {
            self.rows.insert(key);
        } else {
            self.rows.remove(&key);
        }
        Ok(())
    }

    fn event(&mut self, event: Event<'_>, aor: &Parts<'_>, expected: &Parts<'_>) -> Result<(), ()> {
        match event {
            Event::Start(e) => {
                if self.contact.as_ref().is_some_and(|c| c.reading_uri) {
                    return Err(()); // A URI must have no element children.
                }
                if e.namespace != Some(NS) {
                    return Ok(());
                }
                match (e.depth, e.name) {
                    (1, "registration") => self.start_registration(&e, aor)?,
                    (2, "contact") => {
                        if let Some(reg) = &self.registration {
                            self.contact =
                                Some(Contact::new(&e, &mut self.contact_ids, reg.state)?);
                        }
                    }
                    (3, "uri") => {
                        if let Some(contact) = &mut self.contact {
                            if contact.uri.is_some() {
                                return Err(());
                            }
                            contact.uri = Some(String::new());
                            contact.reading_uri = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(text) => {
                if let Some(entry) = self.contact.as_mut().filter(|c| c.reading_uri) {
                    entry.uri.as_mut().ok_or(())?.push_str(text);
                }
            }
            Event::End { depth: 3 } => {
                if let Some(entry) = &mut self.contact {
                    entry.reading_uri = false;
                }
            }
            Event::End { depth: 2 } => {
                if let Some(entry) = self.contact.take() {
                    self.finish_contact(entry, expected)?;
                }
            }
            Event::End { depth: 1 } => self.registration = None,
            Event::End { .. } => {}
        }
        Ok(())
    }

    fn finish(self, version: u32, partial: bool) -> Update {
        let missing = if self.own_seen {
            self.uri_miss.unwrap_or(Detail::NoContact)
        } else {
            self.aor_miss.unwrap_or(Detail::NoRows)
        };
        let profile =
            if !self.matched && (!self.active_shapes.is_empty() || !self.ended_shapes.is_empty()) {
                let scope = if partial { "partial" } else { "full" };
                Some(format!(
                    "scope={scope} active={} ended={}",
                    labels(&self.active_shapes),
                    labels(&self.ended_shapes)
                ))
            } else {
                None
            };
        Update {
            version,
            partial,
            rows: self.rows,
            matched: self.matched,
            unanimous: self.unanimous,
            missing,
            profile,
        }
    }
}

pub(super) fn parse(body: &[u8], current: &RegInfo) -> Result<Option<Update>, Detail> {
    if body.len() > MAX_BYTES {
        return Err(Detail::Document);
    }
    let input = std::str::from_utf8(body).map_err(|_| Detail::Document)?;
    if input.contains("<!DOCTYPE") {
        return Err(Detail::Document);
    }
    let mut metadata = None;
    let mut stale = false;
    let mut invalid = false;
    let mut builder = Builder::default();
    let aor = current.aor.parts();
    let contact = current.contact.parts();
    xml::parse(input, |event| {
        if let Event::Start(ref element) = event {
            if element.depth == 0 {
                metadata = header(element);
                if let Some((version, partial)) = metadata {
                    stale = current.version.is_some_and(|v| version <= v);
                    if !stale && partial {
                        builder.rows.clone_from(&current.rows);
                    }
                }
                return;
            }
        }
        if metadata.is_some() && !stale && !invalid {
            invalid = builder.event(event, &aor, &contact).is_err();
        }
    })
    .map_err(|_| Detail::Document)?;
    // Document errors outrank stale versions, which outrank invalid rows.
    let (version, partial) = metadata.ok_or(Detail::Document)?;
    if stale {
        return Ok(None);
    }
    if invalid || builder.rows.len() > MAX_ROWS {
        return Err(Detail::InvalidRow);
    }
    Ok(Some(builder.finish(version, partial)))
}
