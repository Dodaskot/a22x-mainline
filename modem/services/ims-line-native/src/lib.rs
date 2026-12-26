// SPDX-License-Identifier: GPL-2.0-or-later
//! Convert an MM owner's coherent, authorized observations into the public
//! worker and registration types. No files, clocks, credentials, entropy,
//! transmissions, logging or retry paths live here.
//!
//! The MM owner selects the voice slot and checks Demand in ims-runtime,
//! resolves a unique **home** PLMN, and supplies a new Line per Binding.
//! Pass network observations to the worker in order. Only an initial Prepare
//! may borrow this line's metadata. Registration owns transaction checks,
//! including sequence, deadline, refresh and withdrawal.
#![forbid(unsafe_code)]

pub use a22x_ims_registration::dispatch::{
    adapters::worker::session::{Network, Session},
    client::{Binding, Error, Slot},
};
use a22x_ims_registration::{
    dispatch::{
        adapters::sip::{registration_domain, voice_policy, VoicePolicy},
        client::Kind,
        Output,
    },
    Initial, Path, Profile,
};
pub use a22x_telephony::registration::{CardKey, Snapshot, Status};

type Result<T> = std::result::Result<T, Error>;

pub mod access;
pub mod iwlan;
mod retained;
pub use retained::{InitialFields, Retained, Scope};

/// One complete, integer-valued media-stock.json voice_by_plmn entry.
/// Supply None for an unreadable, incomplete or non-integer row. The key
/// remains a string so leading zeros and 2/3-digit MNCs stay distinct.
pub struct VoiceRow<'a> {
    pub plmn: &'a str,
    pub secure_client_port: i64,
    pub secure_server_port: i64,
    pub ringing_timer: i64,
    pub ringback_timer: i64,
    pub subscriber_timer: i64,
}

impl VoiceRow<'_> {
    fn values(self) -> [i64; 5] {
        [
            self.secure_client_port,
            self.secure_server_port,
            self.ringing_timer,
            self.ringback_timer,
            self.subscriber_timer,
        ]
    }
}

/// MM has already checked the driver run and paired observations. Never
/// infer SIM2 packet LTE from the union of CS and PS access technologies.
pub enum Radio {
    /// Public fields of the current MM primary radio. An unknown access
    /// mask cannot establish LTE, even with an attached packet domain.
    Primary {
        card: Status,
        packet: u32,
        access: u32,
    },
    /// Exact primary predicate if the owner retained the validated fields
    /// before the MM projection discarded access on an ambiguous report.
    PrimaryRaw {
        card: Status,
        registered: u8,
        act: u8,
    },
    /// The current independent card witness and its complete v2 sample.
    Secondary { card: CardKey, sample: Snapshot },
    /// The operator's ePDG instead of a cell. up: its tunnel still stands.
    Wlan { up: bool },
}

impl Radio {
    fn state(self, slot: Slot) -> Result<(bool, bool)> {
        let (ready, lte) = match (slot, self) {
            (
                Slot::One,
                Self::Primary {
                    card,
                    packet,
                    access,
                },
            ) => {
                if packet > 2 {
                    return Err(Error::InvalidArgs);
                }
                (
                    card == Status::Ready,
                    packet == 2 && access & (1 << 14) != 0,
                )
            }
            (
                Slot::One,
                Self::PrimaryRaw {
                    card,
                    registered,
                    act,
                },
            ) => {
                if registered & !12 != 0 {
                    return Err(Error::InvalidArgs);
                }
                (card == Status::Ready, registered & 8 != 0 && act == 33)
            }
            (Slot::Two, Self::Secondary { card, sample }) => {
                if card != sample.key() {
                    return Err(Error::Stale);
                }
                let packet = sample
                    .ps()
                    .is_some_and(|p| p.event > card.card_event && p.registered() && p.act == 33);
                (sample.status() == Status::Ready, packet)
            }
            (_, Self::Wlan { up }) => (up, up),
            _ => return Err(Error::Stale),
        };
        Ok((ready, ready && lte))
    }
}

/// The owner allocates opaque path handles in advertised P-CSCF order.
pub struct Ids {
    pub primary: u64,
    pub backup: Option<u64>,
}

/// A local projection. Never contains a user, Call-ID or credentials.
/// Drop it on withdrawal, a new generation or a changed home profile.
pub struct Line {
    owner: Binding,
    home: Box<str>,
    domain: String,
    policy: VoicePolicy,
    eligible: Option<Session>,
    paths: Vec<Path>,
}

impl Line {
    /// home_plmn is already resolved by the trusted home reader or dial
    /// plan. The currently visited PLMN is never a substitute.
    pub fn new(owner: Binding, home_plmn: &str, row: Option<VoiceRow<'_>>) -> Result<Self> {
        if owner.generation == 0 {
            return Err(Error::Stale);
        }
        let domain = registration_domain(home_plmn).map_err(|_| Error::InvalidArgs)?;
        let policy = voice_policy(
            home_plmn,
            row.filter(|r| r.plmn == home_plmn).map(VoiceRow::values),
        );
        Ok(Self {
            owner,
            home: home_plmn.into(),
            domain,
            policy,
            eligible: None,
            paths: Vec::with_capacity(2),
        })
    }

    pub fn binding(&self) -> Binding {
        self.owner
    }
    pub fn domain(&self) -> &str {
        &self.domain
    }
    pub fn policy(&self) -> VoicePolicy {
        self.policy
    }
    /// Before the first use of this line: see `VoicePolicy::moved`.
    pub fn move_ports(&mut self, step: u64) {
        self.policy = self.policy.moved(step);
    }

    /// Supply the session observed on this binding's interface in the same
    /// turn. The owner passes the result as Observation::Network. Preserve a
    /// surviving bearer during a short CS excursion so the worker alone
    /// decides its grace interval. Failed observations revoke eligibility.
    pub fn network(
        &mut self,
        current: Binding,
        radio: Radio,
        session: Option<Session>,
    ) -> Result<Network> {
        self.eligible = None;
        self.paths.clear();
        if current != self.owner {
            return Err(Error::Stale);
        }
        let (ready, lte) = radio.state(current.slot)?;
        let session = session.filter(|_| ready);
        if lte {
            self.eligible = session;
        }
        Ok(Network { lte, session })
    }

    /// Same conversion when the owner has the slot's alias and a shared
    /// address snapshot. Delegate proxy filtering and interface selection
    /// to the same Session parser used by the worker.
    pub fn snapshot(
        &mut self,
        current: Binding,
        radio: Radio,
        alias: Option<&str>,
        if_inet6: Option<&str>,
    ) -> Result<Network> {
        let session = alias
            .zip(if_inet6)
            .and_then(|(a, i)| Session::parse(current.slot, a, i));
        self.network(current, radio, session)
    }

    /// Borrow the owner's already selected metadata for this call only.
    /// No path is fabricated. A fresh Prepare must still be admitted by
    /// Registration::prepare or Registration::prepare_for_worker.
    pub fn initial<'a>(
        &'a mut self,
        output: &Output,
        user: &'a str,
        call_id: &'a str,
        ids: Ids,
    ) -> Result<Initial<'a>> {
        let Output::Prepare {
            key,
            ticket,
            session,
            ..
        } = *output
        else {
            return Err(Error::WrongState);
        };
        if key.binding != self.owner
            || ticket.owner != self.owner
            || key.serial == 0
            || ticket.serial == 0
        {
            return Err(Error::Stale);
        }
        if ticket.kind != Kind::Initial {
            return Err(Error::WrongState);
        }
        if self.eligible != Some(session) {
            return Err(Error::Stale);
        }
        if ids.primary == 0
            || ids.backup == Some(0)
            || ids.backup == Some(ids.primary)
            || ids.backup.is_some() != session.backup().is_some()
        {
            return Err(Error::InvalidArgs);
        }
        self.paths.clear();
        self.paths.push(Path {
            id: ids.primary,
            peer: session.primary(),
        });
        if let Some((id, peer)) = ids.backup.zip(session.backup()) {
            self.paths.push(Path { id, peer });
        }
        Ok(Initial {
            home: &self.home,
            profile: Profile {
                owner: self.owner,
                user,
                domain: &self.domain,
                call_id,
                policy: self.policy,
            },
            paths: &self.paths,
        })
    }
}

#[cfg(test)]
mod tests;
