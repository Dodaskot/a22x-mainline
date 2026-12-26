//! Voice codec result and the HD mark (IMS-13, IMS-14).
//!
//! The mark is true only while the call is active, the negotiated codec is
//! wideband, and media is actually flowing both ways. Holding, a switch to
//! narrowband, a lost stream or the end of the call clear it at once. An
//! offer that lists a codec does not make that codec active.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Codec {
    Narrow,
    Wide,
}

/// Rate in Hz of the negotiated payload (8000 or 16000); anything else is not
/// reported as a known quality.
pub fn from_clock(hz: u32) -> Option<Codec> {
    match hz {
        8000 => Some(Codec::Narrow),
        16000 => Some(Codec::Wide),
        _ => None,
    }
}

/// First codec of the offer that both sides support, in offer order.
pub fn negotiate(offer: &[u32], supported: &[u32]) -> Option<Codec> {
    offer
        .iter()
        .copied()
        .find(|hz| supported.contains(hz) && from_clock(*hz).is_some())
        .and_then(from_clock)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Hd {
    pub active: bool,
    pub held: bool,
    pub codec: Option<Codec>,
    pub rx: bool,
    pub tx: bool,
}

impl Hd {
    pub fn mark(&self) -> bool {
        self.active && !self.held && self.codec == Some(Codec::Wide) && self.rx && self.tx
    }
    pub fn media(&mut self, rx: bool, tx: bool) {
        self.rx = rx;
        self.tx = tx;
    }
    /// A re-INVITE or hold/resume result: the new codec replaces the old; an
    /// unknown result clears it instead of keeping the previous quality.
    pub fn renegotiated(&mut self, codec: Option<Codec>) {
        self.codec = codec;
    }
    pub fn end(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_order_and_no_common_format() {
        assert_eq!(negotiate(&[16000, 8000], &[8000, 16000]), Some(Codec::Wide));
        assert_eq!(negotiate(&[16000, 8000], &[8000]), Some(Codec::Narrow));
        assert_eq!(negotiate(&[16000], &[8000]), None, "nothing in common");
        assert_eq!(
            negotiate(&[32000, 8000], &[32000, 8000]),
            Some(Codec::Narrow),
            "unknown rate skipped"
        );
        assert_eq!(negotiate(&[], &[8000]), None);
    }

    #[test]
    fn hd_needs_wide_active_and_media_both_ways() {
        let mut h = Hd {
            active: true,
            codec: Some(Codec::Wide),
            ..Hd::default()
        };
        assert!(!h.mark(), "accepted but no RTP yet");
        h.media(true, false);
        assert!(!h.mark(), "one direction only");
        h.media(true, true);
        assert!(h.mark());
        h.held = true;
        assert!(!h.mark());
        h.held = false;
        assert!(h.mark(), "back from hold");
        h.media(false, true);
        assert!(!h.mark(), "lost stream");
    }

    #[test]
    fn codec_change_in_the_middle_follows_the_new_codec() {
        let mut h = Hd {
            active: true,
            codec: Some(Codec::Wide),
            rx: true,
            tx: true,
            held: false,
        };
        h.renegotiated(Some(Codec::Narrow));
        assert!(!h.mark());
        h.renegotiated(Some(Codec::Wide));
        assert!(h.mark());
        h.renegotiated(None);
        assert!(!h.mark(), "unknown result is not HD");
        assert_eq!(from_clock(12345), None);
    }

    #[test]
    fn end_clears_everything() {
        let mut h = Hd {
            active: true,
            codec: Some(Codec::Wide),
            rx: true,
            tx: true,
            held: false,
        };
        h.end();
        assert_eq!(h, Hd::default());
        assert!(!h.mark());
    }
}
