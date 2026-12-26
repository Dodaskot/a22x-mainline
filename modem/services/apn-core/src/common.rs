//! One public, anonymous Internet profile shared by every GSM provider
//! advertising a home network. Never rank by order, slot or visited network.
//! The Android-format view may come from the same package as MBPI. It is
//! a consistency check on every duplicate, not a second provider vote.

use super::catalogue::{document, safe_initial_row};
use super::{valid_apn, valid_home};
use ims_reginfo::xml::{parse, Element, Event};
use std::collections::{BTreeMap, BTreeSet};

type Names = BTreeSet<String>;

/// A bounded, immutable directory. No subscriber information is accepted.
pub struct CommonInternet(BTreeMap<String, String>);

fn network(node: &Element<'_>) -> Option<String> {
    let (country, network) = (node.attr("mcc")?, node.attr("mnc")?);
    if country.len() != 3 || !matches!(network.len(), 2 | 3) {
        return None;
    }
    let code = format!("{country}{network}");
    valid_home(&code).then_some(code)
}

#[derive(Default)]
struct Group {
    homes: Names,
    choices: Names,
    excluded: Names,
    restricted: bool,
}

impl Group {
    fn include(&mut self, candidate: Candidate) {
        if let Some(name) = candidate.name {
            if candidate.usable && candidate.internet {
                self.choices.insert(name);
            } else {
                self.excluded.insert(name);
            }
        }
    }

    fn merge(mut self, directory: &mut BTreeMap<String, Names>, budget: &mut usize) -> Option<()> {
        if self.restricted {
            self.choices.clear();
        }
        self.choices.retain(|n| !self.excluded.contains(n));
        // Bound fan-out even for a single enormous many-to-many group.
        *budget = budget.checked_sub(self.homes.len().checked_mul(self.choices.len())?)?;
        for home in self.homes {
            directory
                .entry(home)
                .and_modify(|previous| previous.retain(|n| self.choices.contains(n)))
                .or_insert_with(|| self.choices.clone());
        }
        Some(())
    }
}

struct Candidate {
    name: Option<String>,
    usable: bool,
    internet: bool,
    text_allowed: bool,
}

impl Candidate {
    fn new(node: &Element<'_>) -> Self {
        Self {
            name: node
                .attr("value")
                .filter(|n| valid_apn(n))
                .map(str::to_ascii_lowercase),
            usable: node.attribute_count() == 1,
            internet: false,
            text_allowed: false,
        }
    }

    fn field(&mut self, node: &Element<'_>) {
        self.text_allowed = matches!(node.name, "name" | "dns");
        self.usable &= node.depth == 5
            && match node.name {
                "usage" if !self.internet => {
                    self.internet =
                        node.attr("type") == Some("internet") && node.attribute_count() == 1;
                    self.internet
                }
                "name" => node.attribute_count() == usize::from(node.attr("xml:lang").is_some()),
                "dns" => node.attribute_count() == 0,
                "plan" => {
                    node.attribute_count() == 1
                        && matches!(node.attr("type"), Some("prepaid" | "postpaid"))
                }
                _ => false,
            };
    }
}

fn candidates(raw: &[u8]) -> Option<BTreeMap<String, String>> {
    let mut groups = BTreeMap::new();
    let mut budget = 65536usize;
    let mut provider = false;
    let mut network_id = false;
    let mut group = None;
    let mut candidate = None;
    let mut valid = true;
    parse(document(raw)?, |event| {
        if !valid {
            return;
        }
        match event {
            Event::Start(node) => {
                if network_id || node.namespace.is_some() {
                    valid = false;
                    return;
                }
                match (node.depth, node.name) {
                    (0, "serviceproviders") | (1, "country") => (),
                    (2, "provider") => provider = true,
                    (0 | 1, _) => valid = false,
                    (3, "gsm") if provider => {
                        group = Some(Group {
                            restricted: node.attribute_count() != 0,
                            ..Group::default()
                        });
                    }
                    (4, "network-id") if group.is_some() => {
                        if let (Some(g), Some(home)) = (group.as_mut(), network(&node)) {
                            g.restricted |= node.attribute_count() != 2;
                            g.homes.insert(home);
                            network_id = true;
                        } else {
                            valid = false;
                        }
                    }
                    (4, "apn") if group.is_some() => candidate = Some(Candidate::new(&node)),
                    (
                        _,
                        "network-id" | "apn" | "gsm" | "provider" | "country" | "serviceproviders",
                    ) => valid = false,
                    (
                        4,
                        "balance-check" | "balance-top-up" | "voicemail" | "msisdn-query"
                        | "visual-voicemail",
                    ) => (),
                    (4, _) if group.is_some() => {
                        if let Some(g) = &mut group {
                            g.restricted = true;
                        }
                    }
                    _ => {
                        if let Some(apn) = &mut candidate {
                            apn.field(&node);
                        }
                    }
                }
            }
            Event::Text(text) => {
                if network_id && !text.trim_ascii().is_empty() {
                    valid = false;
                }
                if let Some(apn) = &mut candidate {
                    apn.usable &= apn.text_allowed || text.trim_ascii().is_empty();
                }
            }
            Event::End { depth: 5 } => {
                if let Some(apn) = &mut candidate {
                    apn.text_allowed = false;
                }
            }
            Event::End { depth: 2 } => provider = false,
            Event::End { depth: 4 } => {
                network_id = false;
                if let (Some(g), Some(apn)) = (group.as_mut(), candidate.take()) {
                    g.include(apn);
                }
            }
            Event::End { depth: 3 } => {
                if let Some(g) = group.take() {
                    valid = g.merge(&mut groups, &mut budget).is_some();
                }
            }
            _ => (),
        }
    })
    .ok()?;
    valid.then(|| {
        groups
            .into_iter()
            .filter_map(|(home, mut choices)| {
                if choices.len() == 1 {
                    Some((home, choices.pop_first()?))
                } else {
                    None
                }
            })
            .collect()
    })
}

impl CommonInternet {
    /// MBPI must already have its known external DTD declaration removed.
    /// Parse once on admission. Discard provisional results on any parse error.
    pub fn from_catalogues(mbpi: &[u8], android: &[u8]) -> Option<Self> {
        let mut choices = candidates(mbpi)?;
        let mut seen = BTreeSet::new();
        let mut valid = true;
        parse(document(android)?, |event| match event {
            Event::Start(node) if node.namespace.is_none() => match (node.depth, node.name) {
                (0, "apns") => (),
                (1, "apn") => {
                    // MBPI also exports provider-only rows without a network id.
                    if node.attr("mcc") == Some("") && node.attr("mnc") == Some("") {
                        return;
                    }
                    let Some(home) = network(&node) else {
                        valid = false;
                        return;
                    };
                    if choices.get(&home).is_some_and(|wanted| {
                        node.attr("apn")
                            .is_some_and(|name| wanted.eq_ignore_ascii_case(name))
                    }) {
                        if safe_initial_row(&node) {
                            seen.insert(home);
                        } else {
                            choices.remove(&home);
                        }
                    }
                }
                _ => valid = false,
            },
            Event::Start(_) => valid = false,
            Event::Text(text) if !text.trim_ascii().is_empty() => valid = false,
            _ => (),
        })
        .ok()?;
        choices.retain(|home, _| seen.contains(home));
        valid.then_some(Self(choices))
    }

    /// The caller validates the current home binding on every use.
    pub fn get(&self, home: &str) -> Option<&str> {
        self.0.get(home).map(String::as_str)
    }
}
