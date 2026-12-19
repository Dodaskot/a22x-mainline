//! Optional shared-reader integration. Voice remains the sole owner of
//! locally ended INVITEs. No copy of the voice table or second reader is kept.
use crate::{Dialogs, Error, Transport};
use a22x_ims_core::header;

/// Borrow only the identity and deadline of a detached voice leg.
pub struct Ended<P, D> {
    pub owner: P,
    pub dialog: D,
    pub until_ms: u64,
}

pub trait LateVoice {
    /// Include the binding generation and current registration in this key.
    type Owner: Copy + Eq;
    type Dialog;
    fn current(&self) -> Self::Owner;
    fn ended(&self, call_id: &str) -> Option<Ended<Self::Owner, Self::Dialog>>;
    fn deliver(&mut self, dialog: Self::Dialog, message: &str) -> Result<(), Error>;
}

impl Dialogs {
    /// A recognized final or provisional reply belongs to the detached voice
    /// leg, even after its deadline or if delivery to that leg fails.
    pub fn late_voice<V: LateVoice>(
        source: V::Owner,
        now_ms: u64,
        message: &str,
        voice: &mut V,
        io: &impl Transport,
    ) -> bool {
        if !message.starts_with("SIP/2.0 ") {
            return false;
        }
        let call_id = header(message, "Call-ID");
        if call_id.is_empty() {
            return false;
        }
        let Some(ended) = voice.ended(call_id) else {
            return false;
        };
        if ended.owner == source
            && voice.current() == source
            && now_ms < ended.until_ms
            && io.usable()
        {
            // Voice owns its own failure receipt. Never reclassify this
            // packet as belonging to another call or repeat the operation.
            let _ = voice.deliver(ended.dialog, message);
        }
        true
    }

    /// Take one item from the owner's existing reader. The callback reports
    /// BOOTTIME milliseconds after the wait. Return unrelated items intact,
    /// including any arrival metadata retained by the caller's wrapper.
    pub fn read<V: LateVoice, M: AsRef<str>>(
        &mut self,
        source: V::Owner,
        timeout_ms: u64,
        receive: impl FnOnce(u64) -> Result<(u64, Option<M>), Error>,
        voice: &mut V,
        io: &mut impl Transport,
    ) -> Result<Option<M>, Error> {
        let (now_ms, Some(item)) = receive(timeout_ms)? else {
            return Ok(None);
        };
        let text = item.as_ref();
        if Self::late_voice(source, now_ms, text, voice, io) {
            return Ok(None);
        }
        // The shared reader selects the long header. Stream framing has
        // already expanded compact fields for canonicalized requests.
        let cid = header(text, "Call-ID");
        if !cid.is_empty() && self.receive_from(now_ms, text, cid, source == voice.current(), io) {
            return Ok(None);
        }
        Ok(Some(item))
    }
}
