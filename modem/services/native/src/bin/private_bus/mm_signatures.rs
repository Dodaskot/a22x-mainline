// MM 1.24.2 type signatures, regenerated with tests/generate_signatures.py.
use super::bus::*;

pub fn methods(interface: &str) -> &'static [Method] {
    match interface {
        MM => &[
            ("ScanDevices", "", ""),
            ("SetLogging", "s", ""),
            ("ReportKernelEvent", "a{sv}", ""),
            ("InhibitDevice", "s b", ""),
        ],
        MODEM => &[
            ("Enable", "b", ""),
            ("ListBearers", "", "ao"),
            ("CreateBearer", "a{sv}", "o"),
            ("DeleteBearer", "o", ""),
            ("Reset", "", ""),
            ("FactoryReset", "s", ""),
            ("SetPowerState", "u", ""),
            ("SetCurrentCapabilities", "u", ""),
            ("SetCurrentModes", "(uu)", ""),
            ("SetCurrentBands", "au", ""),
            ("SetPrimarySimSlot", "u", ""),
            ("GetCellInfo", "", "aa{sv}"),
            ("Command", "s u", "s"),
        ],
        REG => &[
            ("Register", "s", ""),
            ("Scan", "", "aa{sv}"),
            ("SetEpsUeModeOperation", "u", ""),
            ("SetInitialEpsBearerSettings", "a{sv}", ""),
            ("SetNr5gRegistrationSettings", "a{sv}", ""),
            ("DisableFacilityLock", "(us)", ""),
            ("SetCarrierLock", "ay", ""),
            ("SetPacketServiceState", "u", ""),
        ],
        SIMPLE => &[
            ("Connect", "a{sv}", "o"),
            ("Disconnect", "o", ""),
            ("GetStatus", "", "a{sv}"),
        ],
        SIM => &[
            ("SendPin", "s", ""),
            ("SendPuk", "s s", ""),
            ("EnablePin", "s b", ""),
            ("ChangePin", "s s", ""),
            ("SetPreferredNetworks", "a(su)", ""),
        ],
        VOICE => &[
            ("ListCalls", "", "ao"),
            ("DeleteCall", "o", ""),
            ("CreateCall", "a{sv}", "o"),
            ("HoldAndAccept", "", ""),
            ("HangupAndAccept", "", ""),
            ("HangupAll", "", ""),
            ("Transfer", "", ""),
            ("CallWaitingSetup", "b", ""),
            ("CallWaitingQuery", "", "b"),
        ],
        CALL => &[
            ("Start", "", ""),
            ("Accept", "", ""),
            ("Deflect", "s", ""),
            ("JoinMultiparty", "", ""),
            ("LeaveMultiparty", "", ""),
            ("Hangup", "", ""),
            ("SendDtmf", "s", ""),
        ],
        MESSAGING => &[
            ("List", "", "ao"),
            ("SetDefaultStorage", "u", ""),
            ("Delete", "o", ""),
            ("Create", "a{sv}", "o"),
        ],
        SMS => &[("Send", "", ""), ("Store", "u", "")],
        _ => &[],
    }
}

pub fn signals(interface: &str) -> &'static [Signal] {
    match interface {
        MODEM => &[("StateChanged", "i i u")],
        VOICE => &[("CallAdded", "o"), ("CallDeleted", "o")],
        CALL => &[("DtmfReceived", "s"), ("StateChanged", "i i u")],
        MESSAGING => &[("Added", "o b"), ("Deleted", "o")],
        _ => &[],
    }
}
