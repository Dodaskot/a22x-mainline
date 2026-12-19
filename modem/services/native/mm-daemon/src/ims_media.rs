//! Audio belongs to one admitted registration. No CP action or network
//! operation is performed here. The selected file is read once per epoch.
use super::{live, Ports};
use crate::service::ims_live::{Running, Turn};
use a22x_profile_index::Media;
use live::media::cp::Templates;

pub(super) struct Selected<'a> {
    pub(super) running: &'a Running,
    pub(super) turn: &'a Turn<'a>,
}

impl Selected<'_> {
    pub(super) fn ussi<'a>(
        &self,
        worker: u64,
        view: live::ProfileView<'a>,
    ) -> super::Result<Option<(&'a str, &'static str)>> {
        let selection = self.running.selection;
        if worker != self.running.worker
            || view.binding != selection.owner
            || view.home != selection.home.as_str()
        {
            return Err(live::Error::Stale);
        }
        let turn = self.turn;
        let row = turn
            .policy
            .profile
            .ims_ussi(selection.prefs, view.binding, view.home, || {
                let active = turn.selection()?;
                Some((active.owner, active.home, active.prefs))
            })
            .map_err(|_| live::Error::Stale)?;
        if turn.selection() != Some(selection) || turn.policy.current(turn.bus).is_err() {
            return Err(live::Error::Stale);
        }
        Ok(row)
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) enum Installation {
    #[default]
    Waiting,
    Installed,
    Unavailable,
}

fn templates<'a>(m: &Media<'a>) -> Templates<'a> {
    Templates {
        call_info: m.call_info,
        codec: m.codec,
        codec_nb: m.codec_nb,
        dtmf: m.dtmf,
        rtcp: m.rtcp,
        rtcp_mt: m.rtcp_mt,
        media_reset: m.media_reset,
        media_tail: m.media_tail,
        media_end: m.media_end,
    }
}

impl Installation {
    // Refusing a malformed or absent local voice profile affects only IMS
    // audio for this epoch. CS, SMS, data and the registration remain live.
    pub(super) fn install(
        &mut self,
        ports: &mut Ports,
        owner: Selected<'_>,
        worker: u64,
        view: live::ProfileView<'_>,
        recheck: impl FnOnce() -> Option<u64>,
    ) {
        if *self != Self::Waiting {
            return;
        }
        let Selected { running, turn } = owner;
        let selection = running.selection;
        if worker != running.worker
            || view.binding != selection.owner
            || view.home != selection.home.as_str()
            || !ports.accepts_voice(view)
            || turn.selection() != Some(selection)
        {
            return;
        }
        *self = Self::Unavailable;
        let install =
            turn.policy
                .profile
                .ims_media(selection.prefs, view.binding, view.home, |m| {
                    turn.policy.current(turn.bus).ok()?;
                    if turn.selection() != Some(selection) {
                        return None;
                    }
                    install_at(ports, view, m, recheck()?).ok()
                });
        if let Ok(Some(())) = install {
            *self = Self::Installed;
        }
    }
}

fn install_at(
    ports: &mut Ports,
    view: live::ProfileView<'_>,
    m: Media<'_>,
    at: u64,
) -> Result<(), live::Error> {
    if at >= view.until_ns {
        return Err(live::Error::Timeout);
    }
    if !ports.accepts_voice(view) {
        return Err(live::Error::Stale);
    }
    ports.advance(at)?;
    if !ports.usable(view.binding, view.epoch) {
        return Err(live::Error::Stale);
    }
    ports.set_voice(
        view.binding,
        view.epoch,
        templates(&m),
        &[(view.home, m.carrier)],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "ims_media_tests.rs"]
mod tests;
