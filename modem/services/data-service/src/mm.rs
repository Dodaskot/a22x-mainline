//! Pure binding-scoped MM data projection. The owner performs registration,
//! sends the changed fields from the new view and then commits that view.
//! No bus, device, property cache or bearer grant is owned here.
use super::{bearer, net, Binding, Error, Request, Service, Slot};
use bearer::Config;

pub const MODEM: &str = "org.freedesktop.ModemManager1.Modem";
pub const SIMPLE: &str = "org.freedesktop.ModemManager1.Modem.Simple";
pub const BEARER: &str = "org.freedesktop.ModemManager1.Bearer";

/// The method table also supplies the XML extension's signatures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Member {
    pub name: &'static str,
    pub input: &'static str,
    pub output: &'static str,
}

const fn member(name: &'static str, input: &'static str, output: &'static str) -> Member {
    Member {
        name,
        input,
        output,
    }
}

pub fn members(path: &str, interface: &str) -> &'static [Member] {
    const DATA: [Member; 3] = [
        member("ListBearers", "", "ao"),
        member("CreateBearer", "a{sv}", "o"),
        member("DeleteBearer", "o", ""),
    ];
    const CALLS: [Member; 3] = [
        member("GetStatus", "", "a{sv}"),
        member("Connect", "a{sv}", "o"),
        member("Disconnect", "o", ""),
    ];
    const OPERATIONS: [Member; 2] = [member("Connect", "", ""), member("Disconnect", "", "")];
    match (path, interface) {
        (p, MODEM) if p == net::MODEMS[1] => &DATA,
        (p, SIMPLE) if p == net::MODEMS[1] => &CALLS,
        (bearer::BEARER2, BEARER) => &OPERATIONS,
        _ => &[],
    }
}

/// One stable MM object. The enclosing owner retains the export receipt.
/// The object exists before a session is admitted and survives withdrawal.
pub struct Export {
    pub path: &'static str,
    pub interface: &'static str,
    pub methods: &'static [Member],
    pub read_only: &'static [(&'static str, &'static str)],
}

pub fn secondary_bearer() -> Export {
    Export {
        path: bearer::BEARER2,
        interface: BEARER,
        methods: members(bearer::BEARER2, BEARER),
        read_only: &[
            ("Interface", "s"),
            ("Connected", "b"),
            ("ConnectionError", "(ss)"),
            ("Suspended", "b"),
            ("Multiplexed", "b"),
            ("Ip4Config", "a{sv}"),
            ("Ip6Config", "a{sv}"),
            ("Stats", "a{sv}"),
            ("ReloadStatsSupported", "b"),
            ("IpTimeout", "u"),
            ("BearerType", "u"),
            ("ProfileId", "i"),
            ("Properties", "a{sv}"),
        ],
    }
}

pub enum Arguments<'a> {
    Empty,
    Fields(&'a [(&'a str, bearer::Value)]),
    Path(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    /// A different object or a method handled by the enclosing MM owner.
    Fallback,
    Status,
    Bearers,
    Request(Request),
}

/// Decode after checking the exact wire signature. The caller still checks
/// its current binding and authorization and uses Service::prepare for writes.
pub fn route(
    path: &str,
    interface: &str,
    method: &str,
    args: Arguments<'_>,
) -> Result<Route, Error> {
    use Arguments::{Empty, Fields, Path};
    if !members(path, interface).iter().any(|m| m.name == method) {
        return if (path == net::MODEMS[1] && interface == SIMPLE)
            || (path == bearer::BEARER2 && interface == BEARER)
        {
            Err(Error::Unsupported)
        } else {
            Ok(Route::Fallback)
        };
    }
    let req = match (interface, method, args) {
        (MODEM, "ListBearers", Empty) => return Ok(Route::Bearers),
        (MODEM, "CreateBearer", Fields(_)) => Request::CreateBearer,
        (MODEM, "DeleteBearer", Path(p)) => Request::DeleteBearer(bearer::target(p)),
        (SIMPLE, "GetStatus", Empty) => return Ok(Route::Status),
        (SIMPLE, "Connect", Fields(fields)) => {
            if fields
                .iter()
                .any(|(key, v)| *key == "apn-type" && !matches!(v, bearer::Value::U32(_)))
            {
                return Err(Error::InvalidArgs);
            }
            Request::SimpleConnect(bearer::connection_options(fields)?)
        }
        (SIMPLE, "Disconnect", Path(p)) => Request::SimpleDisconnect(bearer::target(p)),
        (BEARER, "Connect", Empty) => Request::BearerConnect,
        (BEARER, "Disconnect", Empty) => Request::BearerDisconnect,
        _ => return Err(Error::InvalidArgs),
    };
    Ok(Route::Request(req))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub binding: Binding,
    pub visible: bool,
    pub state: i32,
    pub max_bearers: u32,
    pub max_active_bearers: u32,
    pub supported_ip_families: u32,
    /// BOOT supplies no verified ICCID. Never substitute the port or a slot alias.
    pub sim_identifier: &'static str,
    pub config: Config,
}

impl Service {
    /// Start with the observer's unmodified state every time. Never feed an
    /// earlier CONNECTED projection back into the registration sample.
    pub fn projection(&self, binding: Binding) -> Result<View, Error> {
        self.require(binding)?;
        let slot = binding.slot;
        let line = self
            .current
            .as_ref()
            .and_then(|s| s.lines[slot as usize].as_ref())
            .filter(|l| l.binding == binding)
            .ok_or(Error::Stale)?;
        Ok(View {
            binding,
            visible: line.visible,
            state: if slot == Slot::One {
                self.primary_state()
            } else {
                self.secondary_state()
            },
            max_bearers: 1,
            max_active_bearers: 1,
            supported_ip_families: bearer::SUPPORTED_IP_FAMILIES,
            sim_identifier: "",
            config: self.bearer.config(slot),
        })
    }
}

/// The adapter serializes only these properties, from the new Config.
/// The empty values of Stats, ProfileId, ConnectionError, Suspended and
/// Multiplexed are invariant for this modem-owned data bearer.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Fields {
    pub interface: bool,
    pub properties: bool,
    pub ipv4: bool,
    pub ipv6: bool,
    pub connected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Signal {
    Bearer(Fields),
    Modem { bearers: bool, state: bool },
    StateChanged { before: i32, after: i32 },
}

impl View {
    pub fn port(self) -> &'static str {
        net::PORTS[self.binding.slot as usize]
    }

    pub fn ports(self) -> &'static [(&'static str, u32)] {
        match self.binding.slot {
            Slot::One => &[(net::PORTS[0], 1), (net::IFACE, 2)],
            Slot::Two => &[(net::PORTS[1], 1)],
        }
    }

    pub fn bearer_path(self) -> &'static str {
        bearer::path(self.binding.slot)
    }

    pub fn active_path(self) -> Option<&'static str> {
        self.config.connected().then(|| self.bearer_path())
    }

    /// The bearer object can stay exported when disconnected. Modem
    /// revisions require two visible views of the same generation. A fresh
    /// publication or removal is handled separately by the object manager.
    pub fn changes(self, old: Self, exported: bool) -> Result<Vec<Signal>, Error> {
        if self.binding != old.binding || self.binding.generation == 0 {
            return Err(Error::Stale);
        }
        let mut out = Vec::new();
        let connected = self.config.connected();
        let toggled = connected != old.config.connected();
        if exported && self.config != old.config {
            let fields = Fields {
                interface: self.config.interface != old.config.interface,
                properties: self.config.family != old.config.family,
                ipv4: self.config.ipv4 != old.config.ipv4,
                ipv6: self.config.ipv6 != old.config.ipv6,
                connected: toggled && !connected,
            };
            out.push(Signal::Bearer(fields));
            if toggled && connected {
                out.push(Signal::Bearer(Fields {
                    connected: true,
                    ..Default::default()
                }));
            }
        }
        let state = self.state != old.state;
        if self.visible && old.visible && (toggled || state) {
            out.push(Signal::Modem {
                bearers: toggled,
                state,
            });
            if state {
                out.push(Signal::StateChanged {
                    before: old.state,
                    after: self.state,
                });
            }
        }
        Ok(out)
    }
}

/// Diagnostics contain a public category only. A refusal never confers
/// authority on either line. Successful publication clears the old reason.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    Hidden,
    DataOff,
    WrongLane,
    PeerConnected,
    Settling,
    PeerBusy,
    Changed,
}

#[derive(Default)]
pub struct Refusals(Option<(Binding, Refusal)>);

impl Refusals {
    pub fn changed(&mut self, binding: Binding, reason: Refusal) -> bool {
        self.0.replace((binding, reason)) != Some((binding, reason))
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}
