"""Generate type-only MM method/signal signatures from official installed XML."""
from pathlib import Path
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
INTERFACES = {
    "MM": "",
    "MODEM": ".Modem",
    "REG": ".Modem.Modem3gpp",
    "SIMPLE": ".Modem.Simple",
    "SIM": ".Sim",
    "VOICE": ".Modem.Voice",
    "CALL": ".Call",
    "MESSAGING": ".Modem.Messaging",
    "SMS": ".Sms",
}


def main():
    output = ["// MM 1.24.2 type signatures, regenerated with tests/generate_signatures.py.",
              "use super::bus::*;", ""]
    for node, args, array in [("method", ("in", "out"), "Method"), ("signal", ("out",), "Signal")]:
        output.extend([f"pub fn {node}s(interface: &str) -> &'static [{array}] {{",
                       "    match interface {"])
        for constant, suffix in INTERFACES.items():
            filename = f"org.freedesktop.ModemManager1{suffix}.xml"
            interface = ET.parse(Path("/usr/share/dbus-1/interfaces") / filename).find("interface")
            members = []
            for item in interface.findall(node):
                default = "in" if node == "method" else "out"
                parts = [item.get("name")] + [" ".join(
                    arg.get("type") for arg in item.findall("arg")
                    if arg.get("direction", default) == direction) for direction in args]
                members.append("            (" + ", ".join(f'"{p}"' for p in parts) + "),")
            if members:
                output.extend([f"        {constant} => &[", *members, "        ],"])
        output.extend(["        _ => &[],", "    }", "}", ""])
    (ROOT / "src/bin/private_bus/mm_signatures.rs").write_text("\n".join(output))


if __name__ == "__main__":
    main()
