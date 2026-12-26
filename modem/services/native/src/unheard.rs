//! Requests which ask for no answer are dropped, as they always were. A client
//! library sets that flag by itself when a program passes no callback, so the
//! program never learns that nothing happened. This names such a request for
//! the journal: by fixed words only, never by what a client wrote.

/// Interface and method of a request, both from the service's own lists.
pub type Known = (&'static str, &'static str);

#[derive(Default)]
pub struct Unheard(Vec<(Option<Known>, u32)>);

impl Unheard {
    /// The line for this request, at its 1st, 2nd, 4th, 8th... time. One entry
    /// for each known method and one for all others bound both the memory and
    /// the journal.
    pub fn line(&mut self, request: Option<Known>) -> Option<String> {
        let at = self.0.iter().position(|(known, _)| *known == request);
        let at = at.unwrap_or_else(|| {
            self.0.push((request, 0));
            self.0.len() - 1
        });
        let count = &mut self.0[at].1;
        *count = count.saturating_add(1);
        let (interface, member) = request.unwrap_or(("unknown", "unknown"));
        count.is_power_of_two().then(|| {
            format!("request without a wish for an answer dropped: {interface}.{member}, {count} so far")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_stays_a_few_lines_and_each_method_has_its_own() {
        let mut unheard = Unheard::default();
        let held = Some(("org.example.Call", "SetHeld"));
        let lines: Vec<_> = (0..1000).filter_map(|_| unheard.line(held)).collect();
        assert_eq!(lines.len(), 10);
        assert!(lines[0].ends_with("org.example.Call.SetHeld, 1 so far"));
        assert!(lines[9].ends_with(", 512 so far"));
        assert!(unheard.line(None).unwrap().contains("unknown.unknown, 1 "));
        assert_eq!(unheard.0.len(), 2);
    }
}
