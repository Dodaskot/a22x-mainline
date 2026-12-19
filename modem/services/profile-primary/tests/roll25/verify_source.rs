//! Use the original private decoders on bounded synthetic snapshots.
use super::*;
pub(crate) fn fixture(label: &str, event: u32) -> Result<Option<Radio>> {
    let text = format!(
        "SIM1 {label} events={event} latest={label}\nSIM2 NO_REPORT events=0 latest=NO_REPORT\n"
    );
    let card = primary_card(text.as_bytes())?;
    primary(b"registered=8 domain=3 state=2 act=33 scg=0", card)
}
