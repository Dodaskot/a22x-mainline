//! Coordinate an explicitly supplied secondary reader and the existing D18
//! inbox owner. No source is attached implicitly. In particular, losing a
//! paired reader never authorizes reinterpreting a spool as a second line.
use super::{Backend, Context, Inbox, Result, Scan, Service, Update};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Attachment<T> {
    pub key: T,
    pub stored: bool,
    pub secondary_only: bool,
}

/// Owner callbacks for an already selected paired source. The key denotes the
/// same attachment throughout stage, close and refresh, even if close detaches
/// it. A refresh on a closed attachment is a no-op.
pub trait PairedSource {
    type Key: Copy;
    fn drive_plan(&mut self) -> Result<()>;
    fn quarantine_plan(&mut self);
    fn current(&self) -> Option<Attachment<Self::Key>>;
    fn stage(&mut self, key: Self::Key) -> Result<()>;
    fn close(&mut self, key: Self::Key);
    fn refresh(&mut self, key: Self::Key);
    fn required(&self) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Poll {
    /// This owner must not drive the ordinary inbox on this iteration.
    Paired,
    /// Hand off once to the existing inbox worker and MMS filter.
    Primary(Scan),
}

impl Service {
    /// Complete expired sends before advancing any receiving source. The
    /// caller still drains all replies when the selected reader is unavailable.
    /// Without a paired source, Service::poll is the direct D18 entry point.
    pub fn sms_poll(
        &mut self,
        core: &mut Backend,
        ctx: Context,
        inbox: Option<&Inbox>,
        paired: &mut impl PairedSource,
    ) -> Result<(Update, Poll)> {
        let (update, scan) = self.poll(core, ctx, inbox)?;
        if paired.drive_plan().is_err() {
            paired.quarantine_plan();
            if let Some(reader) = paired.current().filter(|r| r.stored) {
                paired.close(reader.key);
            }
        }
        if let Some(reader) = paired.current() {
            if reader.stored && paired.stage(reader.key).is_err() {
                paired.close(reader.key);
            }
            paired.refresh(reader.key);
            if !reader.secondary_only {
                return Ok((update, Poll::Paired));
            }
        }
        Ok((
            update,
            if paired.required() {
                Poll::Paired
            } else {
                Poll::Primary(scan)
            },
        ))
    }
}
