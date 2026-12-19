//! MM Bearer and Simple. Every object is a projection of a live binding.
//! No address, APN, subscriber identifier or credentials are retained here.
use crate::{api::Response, bus::*, engine::Completion};
use a22x_bearer_core as bearer;
use a22x_network_core as net;
use bearer::{Binding, Config, Error, Request, Slot, StaticIp, Success, Target};
use dbus::arg::ArgType;
use dbus::Message;

type Result<T> = std::result::Result<T, Error>;

pub fn contains(iface: &str, member: &str) -> bool {
    matches!(
        (iface, member),
        (SIMPLE, "Connect" | "Disconnect")
            | (BEARER, "Connect" | "Disconnect")
            | (MODEM, "CreateBearer" | "DeleteBearer")
    )
}
fn ip<A: std::fmt::Display, const N: usize>(record: &Option<StaticIp<A, N>>) -> Props {
    let Some(ip) = record else {
        return properties! {"method"=>bearer::IP_METHOD_NONE};
    };
    let mut fields = properties! {"method"=>bearer::IP_METHOD_STATIC,"address"=>ip.address.to_string(),"prefix"=>ip.prefix,"mtu"=>ip.mtu};
    if let Some(gw) = ip.gateway.as_ref() {
        fields.insert("gateway".to_owned(), value(gw.to_string()));
    }
    for (index, server) in ip.dns.iter().flatten().enumerate() {
        fields.insert(format!("dns{}", index + 1), value(server.to_string()));
    }
    fields
}

fn configuration(c: &Config, previous: Option<&Config>) -> Props {
    let mut changed = Props::new();
    if previous.is_none_or(|old| old.interface != c.interface) {
        changed.insert("Interface".into(), value(c.interface.to_owned()));
    }
    if previous.is_none_or(|old| old.ipv4 != c.ipv4) {
        changed.insert("Ip4Config".into(), value(ip(&c.ipv4)));
    }
    if previous.is_none_or(|old| old.ipv6 != c.ipv6) {
        changed.insert("Ip6Config".into(), value(ip(&c.ipv6)));
    }
    if previous.is_none_or(|old| old.family != c.family) {
        let mut properties = Props::new();
        if let Some(family) = c.family {
            properties.insert("ip-type".into(), value(family as u32));
        }
        changed.insert("Properties".into(), value(properties));
    }
    changed
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub owner: Binding,
    pub config: Config,
    pub state: i32,
}

pub(crate) fn paths(slot: Slot, connected: bool, mms: bool) -> Vec<ObjectPath> {
    if !connected {
        return Vec::new();
    }
    let mut paths = vec![bearer::path(slot).into()];
    if slot == Slot::One && mms {
        paths.push(bearer::MMS_BEARER.into());
    }
    paths
}

impl View {
    pub fn path(self) -> ObjectPath {
        bearer::path(self.owner.slot).into()
    }

    pub fn list(self) -> Vec<ObjectPath> {
        self.list_with_mms(false)
    }

    fn list_with_mms(self, active: bool) -> Vec<ObjectPath> {
        paths(
            self.owner.slot,
            self.config.connected(),
            active && self.state == 11,
        )
    }
    pub fn modem(self, fields: &mut Interfaces) {
        let Some(m) = fields.get_mut(MODEM) else {
            return;
        };
        let slot = self.owner.slot;
        let port = net::PORTS[slot as usize].to_owned();
        let mut ports = vec![(port.clone(), 1u32)];
        if slot == Slot::One {
            ports.push((net::IFACE.to_owned(), 2))
        }
        m.extend(
            properties! {"PrimaryPort"=>port,"Ports"=>ports,"MaxBearers"=>1u32,
            "MaxActiveBearers"=>1u32,"SupportedIpFamilies"=>bearer::SUPPORTED_IP_FAMILIES,
            "Bearers"=>self.list(),"State"=>self.state},
        );
    }
    pub fn discover(self) -> Interfaces {
        let mut p = configuration(&self.config, None);
        p.extend(properties! {
            "Connected"=>self.config.connected(),"ConnectionError"=>(String::new(),String::new()),
            "Suspended"=>false,"Multiplexed"=>false,"Stats"=>Props::new(),
            "ReloadStatsSupported"=>bearer::RELOAD_STATS_SUPPORTED,
            "IpTimeout"=>bearer::IP_TIMEOUT_S,"BearerType"=>bearer::BEARER_TYPE,
            "ProfileId"=>bearer::PROFILE_ID
        });
        Interfaces::from([(BEARER.into(), p)])
    }

    /// The client must be able to read a complete address before observing
    /// Connected. Withdrawal clears the configuration and flag atomically.
    pub fn changes(self, previous: Config) -> Vec<Message> {
        self.changes_with_mms(previous, false)
    }

    /// An Internet address refresh must not erase a concurrently published
    /// driver-owned path from the modem's PropertiesChanged notification.
    pub fn changes_with_mms(self, previous: Config, active: bool) -> Vec<Message> {
        let mut messages = self.configuration_changes(previous);
        if !messages.is_empty() {
            messages.push(
                signal(&modem(self.owner.slot), PROPS, "PropertiesChanged").append3(
                    MODEM,
                    properties! {"Bearers"=>self.list_with_mms(active)},
                    Vec::<String>::new(),
                ),
            );
        }
        messages
    }

    // The parent modem publishes its list in the same delta as its state.
    // Keep the separate complete withdrawal for a departing binding above.
    pub(crate) fn configuration_changes(self, previous: Config) -> Vec<Message> {
        if self.config == previous {
            return vec![];
        }
        let mut fields = configuration(&self.config, Some(&previous));
        let mut messages = Vec::new();
        let path = self.path();
        let changed = |props: Props| {
            signal(&path, PROPS, "PropertiesChanged").append3(BEARER, props, Vec::<String>::new())
        };
        if self.config.connected() {
            messages.push(changed(fields));
            fields = Props::new();
        }
        if self.config.connected() != previous.connected() {
            fields.insert("Connected".into(), value(self.config.connected()));
        }
        if !fields.is_empty() {
            messages.push(changed(fields));
        }
        messages
    }
}

fn options(message: &Message) -> Result<bearer::Options> {
    let bad = Error::InvalidArgs;
    let mut it = message.iter_init();
    let mut dict = it.recurse(ArgType::Array).ok_or(bad)?;
    let mut fields = Vec::new();
    while dict.arg_type() != ArgType::Invalid {
        if fields.len() == 64 {
            return Err(Error::TooMany);
        }
        let mut entry = dict.recurse(ArgType::DictEntry).ok_or(bad)?;
        let name = entry.read::<&str>().map_err(|_| bad)?;
        let mut inner = entry.recurse(ArgType::Variant).ok_or(bad)?;
        let datum = match inner.arg_type() {
            ArgType::Boolean => bearer::Value::Bool(inner.read().map_err(|_| bad)?),
            ArgType::UInt32 => bearer::Value::U32(inner.read().map_err(|_| bad)?),
            _ => bearer::Value::Other,
        };
        // A malformed or MMS-specific request must never silently connect
        // the general internet bearer on the other physical context.
        if name == "apn-type" && !matches!(datum, bearer::Value::U32(_)) {
            return Err(bad);
        }
        fields.push((name, datum));
        dict.next();
    }
    bearer::connection_options(&fields)
}

pub fn decode(path: &str, iface: &str, member: &str, m: &Message) -> Result<(Slot, Request)> {
    let slot = if iface == BEARER {
        let Target::Internet(slot) = bearer::target(path) else {
            return Err(Error::InvalidArgs);
        };
        slot
    } else {
        Slot::ALL
            .into_iter()
            .find(|&s| path == &*modem(s))
            .ok_or(Error::NotFound)?
    };
    let target = || {
        m.read1::<ObjectPath>()
            .map(|o| bearer::target(&o))
            .map_err(|_| Error::InvalidArgs)
    };
    let request = match (iface, member) {
        (BEARER, "Connect") => Request::BearerConnect,
        (BEARER, "Disconnect") => Request::BearerDisconnect,
        (SIMPLE, "Connect") => Request::SimpleConnect(options(m)?),
        (SIMPLE, "Disconnect") => {
            let object = target()?;
            if m.iter_init().next() {
                return Err(Error::InvalidArgs);
            }
            Request::SimpleDisconnect(object)
        }
        (MODEM, "CreateBearer") => Request::CreateBearer,
        (MODEM, "DeleteBearer") => Request::DeleteBearer(target()?),
        _ => return Err(Error::Unsupported),
    };
    Ok((slot, request))
}
pub fn completion(reply: bearer::Reply) -> Completion {
    Completion {
        owner: reply.binding,
        serial: reply.serial,
        result: reply.result.and_then(|r| match r {
            Success::Empty => Ok(Response::Empty),
            Success::Path(path) if path == bearer::path(reply.binding.slot) => {
                Ok(Response::Path(path.into()))
            }
            Success::Path(_) => Err(Error::Protocol),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::{Dict, Variant};
    fn call(entries: &[(&str, Value)]) -> Message {
        let values = entries
            .iter()
            .map(|(key, v)| (*key, Variant(v.0.box_clone())));
        Message::new_method_call(MM, modem(Slot::Two), SIMPLE, "Connect")
            .unwrap()
            .append1(Dict::new(values))
    }
    #[test]
    fn simple_disconnect_requires_exactly_one_object_path() {
        for slot in Slot::ALL {
            let path = modem(slot);
            let call = || Message::new_method_call(MM, modem(slot), SIMPLE, "Disconnect").unwrap();
            let read = |msg: &Message| decode(&path, SIMPLE, "Disconnect", msg);
            let root = || ObjectPath::from("/");
            assert_eq!(
                read(&call().append1(root())),
                Ok((slot, Request::SimpleDisconnect(Target::All)))
            );
            for bad in [
                call(),
                call().append1("/"),
                call().append2(root(), root()),
                call().append2(root(), 1u32),
            ] {
                assert_eq!(read(&bad), Err(Error::InvalidArgs));
            }
        }
    }
    #[test]
    fn refuses_ambiguous_properties_before_the_lane_can_be_selected() {
        let fields = [("ip-type", value(4u32)), ("allow-roaming", value(false))];
        let msg = call(&fields);
        assert!(contains(SIMPLE, "Connect"));
        let (slot, request) = decode(&modem(Slot::Two), SIMPLE, "Connect", &msg).unwrap();
        assert_eq!(slot, Slot::Two);
        assert_eq!(
            request,
            Request::SimpleConnect(bearer::Options {
                family: Some(bearer::Family::Dual),
                roaming: bearer::Roaming::Home
            })
        );
        for bad in [
            vec![("ip-type", value(4i32))],
            vec![("allow-roaming", value(0u32))],
            vec![("ip-type", value(1u32)), ("ip-type", value(2u32))],
            vec![
                ("roaming-allowance", value(1u32)),
                ("allow-roaming", value(false)),
            ],
            vec![("apn-type", value(0i32))],
        ] {
            assert_eq!(options(&call(&bad)), Err(Error::InvalidArgs));
        }
        assert_eq!(
            options(&call(&[("apn-type", value(8u32))])),
            Err(Error::Unsupported)
        );
    }
    #[test]
    fn internet_refresh_retains_only_the_confirmed_primary_mms_path() {
        let config = |address: &str| {
            let session = bearer::Session::parse(address).unwrap();
            bearer::bearer_config(session, Default::default(), bearer::Family::Dual).unwrap()
        };
        let previous = config("test 2001:db8::11 v4=192.0.2.3 dns4=192.0.2.7");
        let current = config("test 2001:db8::11 v4=192.0.2.4 dns4=192.0.2.7");
        for slot in Slot::ALL {
            let view = View {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                config: current,
                state: 11,
            };
            let changed = view.changes_with_mms(previous, true);
            let props = changed
                .last()
                .unwrap()
                .read3::<String, Props, Vec<String>>()
                .unwrap()
                .1;
            let paths: Vec<_> = props["Bearers"]
                .0
                .as_iter()
                .unwrap()
                .map(|p| p.as_str().unwrap().to_owned())
                .collect();
            if slot == Slot::One {
                assert_eq!(paths, [bearer::BEARER1, bearer::MMS_BEARER]);
            } else {
                assert_eq!(paths, [bearer::BEARER2]);
            }
            assert_eq!(view.list_with_mms(false), vec![view.path()]);
            assert!(View {
                config: Default::default(),
                ..view
            }
            .list_with_mms(true)
            .is_empty());
        }
    }
    #[test]
    fn a_single_family_refresh_and_withdrawal_leave_the_other_family_untouched() {
        let fields = |m: &Message| {
            let (iface, fields, invalid) = m.read3::<String, Props, Vec<String>>().unwrap();
            assert_eq!(iface, BEARER);
            assert!(invalid.is_empty());
            fields
        };
        for slot in Slot::ALL {
            for (family, key, absent) in [
                (bearer::Family::Ipv4, "Ip4Config", "Ip6Config"),
                (bearer::Family::Ipv6, "Ip6Config", "Ip4Config"),
            ] {
                let config = |alias: &str| {
                    let session = bearer::Session::parse(alias).unwrap();
                    bearer::bearer_config(session, Default::default(), family).unwrap()
                };
                let old = config("test 2001:db8::11 v4=192.0.2.3 dns4=192.0.2.7");
                let up = View {
                    owner: Binding {
                        slot,
                        generation: 1,
                    },
                    config: config("test 2001:db8::12 v4=192.0.2.3 dns4=192.0.2.8"),
                    state: 11,
                };
                let refresh = up.configuration_changes(old);
                assert_eq!(refresh.len(), 1);
                let delta = fields(&refresh[0]);
                assert_eq!(delta.len(), 1);
                assert!(delta.contains_key(key));
                assert!(up.configuration_changes(up.config).is_empty());
                let down = View {
                    config: Config::default(),
                    state: 8,
                    ..up
                };
                let revoked = down.configuration_changes(up.config);
                assert_eq!(revoked.len(), 1);
                let delta = fields(&revoked[0]);
                assert_eq!(delta.len(), 4);
                assert_eq!(delta["Connected"].0.as_i64(), Some(0));
                assert_eq!(delta["Interface"].0.as_str(), Some(""));
                assert!(delta.contains_key(key) && delta.contains_key("Properties"));
                assert!(!delta.contains_key(absent));
                assert_eq!(up.path(), down.path());
                assert!(down.discover()[BEARER].contains_key(absent));
                assert!(down.list().is_empty());
            }
        }
    }

    #[test]
    fn publishes_both_families_then_up_and_withdraws_in_one_change() {
        let session =
            bearer::Session::parse("test 2001:db8::11 v4=192.0.2.3 dns4=192.0.2.7").unwrap();
        let c = bearer::bearer_config(session, Default::default(), bearer::Family::Dual).unwrap();
        for slot in Slot::ALL {
            let v = View {
                owner: Binding {
                    slot,
                    generation: 11,
                },
                config: c,
                state: 11,
            };
            let fields = v.discover();
            assert_eq!(fields[BEARER].len(), 13);
            let parse = |m: &Message| m.read3::<String, Props, Vec<String>>().unwrap().1;
            let messages = v.changes(Config::default());
            assert_eq!(messages.len(), 3);
            let set = parse(&messages[0]);
            assert!(
                set.contains_key("Ip4Config")
                    && set.contains_key("Ip6Config")
                    && !set.contains_key("Connected")
            );
            let on = parse(&messages[1]);
            assert_eq!(on["Connected"].0.as_i64(), Some(1));
            assert_eq!(v.list(), vec![v.path()]);
            let down = View {
                config: Config::default(),
                state: 8,
                ..v
            };
            let release = down.changes(c);
            assert_eq!(release.len(), 2);
            let off = parse(&release[0]);
            assert_eq!(off["Connected"].0.as_i64(), Some(0));
            assert!(off.contains_key("Ip4Config") && off.contains_key("Ip6Config"));
            assert!(down.list().is_empty());
        }
    }
}
