"""Verify raw, SHA-bound owner_diff logs and generate a non-overlapping source map."""
import argparse
import ast
from collections import Counter
import csv
import hashlib
import json
from pathlib import Path
import re
import subprocess

HERE = Path(__file__).resolve().parents[1]
SCRIPT = "lib/a22x-modem/a22x-ofono.py"
ORACLE = "native/tests/owner_diff.py"
SOURCE = HERE.parent / "modem-userspace/root-usr/lib/a22x" / SCRIPT
LEGACY = "d5bec35656471cd5f57f981d9c07d2cda594e91cd601e8fc155128cf9e9ab853"
MM = "9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9"
BEFORE = "f36834c6b7c819e904fdd1bd2ef58f3f3668b228"
COLUMNS = """source method from through lines counted verdict basis python_sha256 span_sha256 oracle
python_calls oracle_sha256 rust_symbols rust_sha256 crates stale_crates note_uk""".split()
GAPS = "source method from through lines verdict python_oracles note_uk".split()
# Source lines are unique keys under the checked script SHA, including
# nested callbacks. Symbols are verified in the requested Git tree.
FILES = {"api": "shared/contract", "wire": "shared/pinned", "peer": "shared/ownership",
         "own": "ofono_owner/activation", "auth": "shared/authority", "model": "ofono/model",
         "gate": "ofono_owner/gate", "cli": "ofono_owner/main", **{
             part: "ofono_bridge/" + part for part in ["provider", "runtime", "sms", "voice", "ussd"]}}
LINKS = {
    "49": "api.describe runtime.methods runtime.signals",
    "107": "runtime.serve",
    "111": "sms.receive",
    "131": "runtime.remote runtime.of_error",
    "148": "runtime.start",
    "157": "runtime.serve own.claim",
    "169": "runtime.notify",
    "176": "runtime.send gate.publish",
    "182 194": "wire.method_call gate.invoke gate.defer_mm",
    "187": "peer.verify peer.lost",
    "206 208": "wire.method_call provider.snapshot",
    "216": "provider.apply",
    "227 232": "peer.watch provider.snapshot",
    "241": "peer.lost runtime.serve",
    "250 267": "runtime.notify provider.refresh",
    "289 297": "provider.apply",
    "303": "runtime.discover gate.call_binding",
    "311": "runtime.notify",
    "333": "voice.call_changed voice.update_call",
    "341 346": "voice.voice_signal",
    "351 357": "sms.incoming",
    "363 369": "runtime.handle provider.props",
    "376": "provider.snapshot",
    "397": "model.typed model.text model.uint",
    "400": "runtime.discover",
    "403": "model.project_slot provider.path",
    "419 423 434": "provider.apply",
    "455": "provider.apply sms.withdraw voice.withdraw ussd.withdraw",
    "469 472": "provider.check gate.check_authority",
    "476 486 489": "model.line provider.snapshot",
    "498 510": "model.line provider.add provider.apply",
    "534 542": "provider.refresh runtime.notify",
    "553": "model.line provider.props",
    "575": "model.map provider.snapshot",
    "589 597": "model.line model.pin_required",
    "617": "model.network model.registration model.technology model.signal_percent",
    "635": "runtime.handle api.validate_with",
    "652 654": "gate.control_mm runtime.remote",
    "662": "runtime.handle",
    "677 683 686 692 698 704 710": "api.base_methods runtime.handle",
    "717": "runtime.handle",
    "721": "voice.voice_call",
    "725": "voice.number_valid voice.voice_call",
    "738 746 752": "gate.create_mm voice.invoke_call voice.update_call",
    "765": "voice.voice_call voice.invoke_call",
    "770 773 776": "runtime.methods voice.voice_call",
    "786 798 801": "voice.update_call gate.call_binding",
    "818": "voice.remove",
    "826 829": "sms.message_call",
    "839 846": "sms.valid_destination sms.message_call gate.create_mm",
    "861": "runtime.next_path sms.message_call",
    "867 873 876": "sms.incoming sms.receive",
    "884": "sms.incoming",
    "892": "sms.receive sms.receive_update",
    "914": "ussd.ussd_state ussd.state",
    "917 936": "ussd.start_ussd",
    "927 945": "ussd.ussd_reply",
    "954": "ussd.cancel_ussd",
    "960": "ussd.ussd_update",
    "972 979 985": "voice.update_call",
    "982": "voice.state",
    "988": "voice.props voice.update_call",
    "1003": "voice.update_call runtime.next_path",
    "1010": "voice.call_changed voice.update_call",
    "1018 1029": "voice.remove",
    "1043": "voice.voice_call voice.invoke_call",
    "1064 1073": "sms.message_call",
    "1070": "sms.pending_props",
    "1082": "gate.defer_mm sms.message_call",
    "1085 1088 1092 1103 1106": "sms.reply sms.expire",
    "1115 1123": "sms.finish sms.withdraw",
    "1138": "sms.message_call",
    "1147": "cli.main cli.run runtime.serve",
    "1159": "own.claim peer.lost",
}

REASONS = {
    "107": ("INTENTIONAL", "Журнал без назв абонентів, адрес і вмісту. Успішний запуск повідомляє READY."),
    "131": ("INTENTIONAL", "Переклад типізованих відмов MM. Код відмови залежить від стану і маршруту."),
    "176": ("FIXED_PYTHON", "Сигнали надсилаються лише авторизованим клієнтам, які пройшли виявлення."),
    "187 241 1159": ("INTENTIONAL", "При втраті власника MM завершується весь адаптер. Автопідключення заборонене."),
    "303 403 455 469 472 486": ("FIXED_PYTHON", "Прив’язка до власника MM і покоління картки замість повторного використання шляху."),
    "311 476 489 498 510": ("FIXED_PYTHON", "Повторне читання інвалідованих властивостей. PIN1 і PUK1 блокують служби, PIN2 і PUK2 їх залишають."),
    "333": ("INTENTIONAL", "Фактичний MM публікує і PropertiesChanged, і StateChanged. Rust звіряє типізований стан через PropertiesChanged."),
    "553 589 597": ("INTENTIONAL", "Не поширюються серійний номер, IMSI, ICCID, номери власника й персональний профіль SIM."),
    "677 686 692 698 704 710": ("GAP", "Позитивний синтетичний приймач SIM. Python делегує метод, у ModemAuthority1 відсутній маршрут."),
    "683 717": ("EXPECTED_REFUSAL", "Профіль не змінює властивості SIM і не виконує ручне сканування операторів."),
    "725 839": ("INTENTIONAL", "Неправильний формат дає дозволений oFono код InvalidArguments замість InvalidFormat."),
    "765": ("INTENTIONAL", "Завершення лише одного прив’язаного виклику. Груповий HangupAll недоступний."),
    "770 773": ("GAP", "Немає повноважень для групового керування. Синтетичний приймач засвідчив делегування Python."),
    "776": ("GAP", "На активному виклику Python надсилає DTMF у тестовий приймач. Немає типізованого маршруту Rust."),
    "927 954 960": ("INTENTIONAL", "Скасування повертає Terminated. Мережева подія йде після публікації стану."),
    "1018": ("FIXED_PYTHON", "Невизначений Hangup не доводить локальної причини відключення."),
    "1043": ("INTENTIONAL", "На недоступну дію відповідь NotAvailable, зниклий об’єкт повертає UnknownObject."),
    "1085 1088 1092 1103 1106 1115 1123": ("FIXED_PYTHON", "Завершення залежить від відкладеної відповіді MM, за відсутності підтвердження немає повтору чи нескінченного pending."),
    "1138": ("INTENTIONAL", "Після вилучення об’єкта UnknownObject замість UnknownMethod."),
}
INITIAL = {
    "111 892": ("GAP", "На вході не вистачає SentTime та LocalSentTime."),
    "617": ("GAP", "Для зареєстрованої мережі втрачається тризначний MCC і дво- або тризначний MNC."),
    "721 988 1003 1010 1018": ("GAP", "Відсутні Name, StartTime або підтверджена причина завершення local."),
    "829": ("GAP", "Тип аргументу перевірено перед вибором допустимої назви параметра."),
}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def source_at(revision, filename):
    spec = revision + ":packaging/a22x/native/" + filename
    return subprocess.run(["git", "-C", HERE, "cat-file", "blob", spec],
                          check=True, stdout=subprocess.PIPE, timeout=10).stdout


def index(revision, *, voice_profile=False):
    table = {}
    files = FILES.copy()
    if revision != BEFORE:
        files["timestamp"] = "ofono_bridge/timestamp"
    if voice_profile:
        files["operations"] = "ofono_bridge/voice_operations"
    for alias, file in files.items():
        path = "src/bin/" + file + ".rs"
        code = source_at(revision, path)
        digest = sha(code)
        for n, line in enumerate(code.decode().splitlines(), 1):
            found = re.match(r"\s*(?:pub(?:\(\w+\))? )?fn (\w+)", line)
            if found:
                key = alias + "." + found[1]
                table.setdefault(key, []).append(("native/" + path + f"#{found[1]}@{n}", digest))
    return table


def defs(tree, prefix="", parent=None):
    for node in ast.iter_child_nodes(tree):
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)):
            name = prefix + node.name
            yield node, name, parent
            yield from defs(node, name + ".", name)
        else:
            yield from defs(node, prefix, parent)


def expand(data):
    return {int(n): value for keys, value in data.items() for n in keys.split()}


def as_table(path, columns, rows):
    with path.open("x", encoding="utf-8", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=columns, delimiter="\t", lineterminator="\n",
                                extrasaction="ignore")
        writer.writeheader()
        writer.writerows(rows)


def parts(log):
    raw = log.read_text().splitlines()
    if raw[0] == "PASS private files and bus endpoints, loopback only":
        raw = raw[1:]
    assert len(raw) == 1
    data = json.loads(raw[0])
    assert data["source"] == LEGACY and data["daemon"] == MM and data["physical"] == "NOT_RUN"
    return data


def aggregate(data):
    groups = data["groups"]
    registry, visited, signals = {}, set(), [set(), set()]
    calls, lines, scenarios = Counter(), set(), {}
    for name, row in groups.items():
        for key, shape in row["registry"].items():
            assert registry.setdefault(key, shape) == shape
        visited.update(row["methods"])
        for i in (0, 1):
            signals[i].update(row["signals"][i])
        trace = row["python_trace"]
        for pos, count in trace["calls"].items():
            calls[int(pos)] += count
            scenarios.setdefault(int(pos), []).append(name)
        lines.update(trace["lines"])
    methods, declared = [{k for k, shape in registry.items() if shape[0] == t} for t in ("method", "signal")]
    assert len(methods) == 43 and len(declared) == 21 and visited == methods
    no_event = {"VoiceCallManager.BarringActive", "VoiceCallManager.Forwarded"}
    assert (signals[0] | signals[1]) == declared - no_event
    return dict(registry=registry, visited=sorted(visited), python_signals=sorted(signals[0]),
                rust_signals=sorted(signals[1]), declaration_only=sorted(no_event)), calls, lines, scenarios


def classify(group, key, old, new, baseline):
    issue = key.split(".", 1)[1]
    if old == new:
        if isinstance(old, dict) and "error" in old:
            return "EXPECTED_REFUSAL", "Однаковий код відмови обох адаптерів."
        return "MATCH", ""
    if group == "controls" or (group == "calls" and issue in ("transport", "VoiceCallManager.SendTones.active")):
        return "GAP", "MM приймає дію Python у синтетичний приймач, але маршрут Authority1 відсутній."
    if group in ("locked", "generation", "no_ack") or issue == "reused":
        return "FIXED_PYTHON", {
            "locked": "Інвалідація властивостей потребує нового читання, PIN2/PUK2 не блокують служби.",
            "no_ack": "Відсутнє підтвердження не має залишати вічний pending, повтору не було.",
        }.get(group, "Попередній шлях і параметри картки не можна переносити до нового покоління.")
    if group == "departure":
        return "INTENTIONAL", "При зникненні MM Rust звільняє ім’я сервісу без автоматичного перепідключення."
    if group == "supplementary":
        return "INTENTIONAL", "Terminated при Cancel, зміна стану перед сповіщенням про мережевий запит."
    if issue.endswith("gone"):
        return "INTENTIONAL", "На видалений шлях UnknownObject замість загального UnknownMethod."
    if issue.startswith(("Manager.GetModems", "Modem.GetProperties", "SimManager.GetProperties")):
        return "INTENTIONAL", "Ідентифікатори SIM, обладнання і номери власника не публікуються."
    if issue.startswith("NetworkRegistration.GetProperties"):
        return (("GAP", "Відсутній код відвідуваної мережі.") if baseline else
                ("INTENTIONAL", "Mode=auto-only, застарілу потужність сигналу пропущено."))
    if issue.startswith(("MessageManager.SendMessage", "VoiceCallManager.Dial", "VoiceCall.Answer")):
        return "EXPECTED_REFUSAL", "Обидві реалізації відмовляють без дії, публічні коди відмови різні."
    if issue.startswith("VoiceCallManager.SendTones"):
        return "EXPECTED_REFUSAL", "Без чинного виклику або коректного тону обидва клієнти відмовляють без дії."
    if group == "uncertainty" and issue == "signals.remote-end":
        return "FIXED_PYTHON", "Непідтверджений Hangup не є доказом локальної причини завершення."
    if baseline:
        if issue.startswith("MessageManager.SetProperty"):
            return "GAP", "Пріоритет назви і типу властивості не збігається."
        if group == "incoming":
            return "GAP", "Втрачений час, або пропущена порожня текстова доставка."
        if group in ("calls", "uncertainty"):
            return "GAP", "Відсутні поля виклику або підтверджена причина завершення local."
    raise ValueError(f"unreviewed difference {group}.{issue}")


def case_rows(groups, baseline):
    for group, row in sorted(groups.items()):
        assert set(row["python"]) == set(row["rust"])
        for name, old in sorted(row["python"].items()):
            new = row["rust"][name]
            verdict, note = classify(group, name, old, new, baseline)
            yield dict(name=name, scope=group, python=old, rust=new, status=verdict,
                       reason=note, identical=old == new)


def build(revision, raw, target):
    data = parts(raw)
    baseline = revision == BEFORE
    supported = ("0.1.3",) if baseline else ("0.1.4", "0.1.5", "0.1.6")
    assert data["version"] in {f"a22x-ofono-owner {v}" for v in supported}
    assert re.fullmatch("[a-f0-9]{40}", revision)
    if baseline and data["qemu"]:
        assert data["program"] == "53ff43c8e0b604438eab163e36942195db8af3de15939a5154bd375efe48c658"
    doc, calls, lines, scenarios = aggregate(data)
    cases = list(case_rows(data["groups"], baseline))
    assert len(cases) == 316
    normalized = {k: {i: row[i] for i in ("inputs", "registry", "methods", "python",
                  "rust", "stats", "invocations")} for k, row in data["groups"].items()}
    review = sha(json.dumps(normalized, sort_keys=True).encode())
    expected = ("8ea232760f0e7af00ca976bb21a5d2ef196df46cc958d80c781c25d37adc1044" if baseline else
                "a6d65285553fe37c73b01dd03f1e6fe11aebeb42873d6c908bfd535d9a5927d2")
    assert review == expected, review
    # The reviewed source is embedded in the tree. Stale source, missing
    # symbols, new callbacks and missing probes must fail independently.
    text = SOURCE.read_bytes()
    assert sha(text) == LEGACY
    src = text.splitlines(keepends=True)
    extended = data["version"] in ("a22x-ofono-owner 0.1.5", "a22x-ofono-owner 0.1.6")
    assert data["version"].encode() in source_at(revision, "src/bin/ofono_owner/main.rs")
    symbols = index(revision, voice_profile=extended)
    links = expand(LINKS)
    notes = expand(REASONS)
    if extended:
        for start in (770, 773, 776):
            links[start] += (" operations.extended_voice operations.voice_targets gate.read_voice_profile"
                             " gate.check_voice_targets gate.submit_voice gate.invoke")
            notes[start] = ("GAP", "Маршрут Rust потребує VoiceOperations v1. У порівнюваного MM профіль відсутній.")
        links[776] += " operations.tones"
    if data["version"] == "a22x-ofono-owner 0.1.6":
        for start in (765, 1043):
            links[start] += " voice.single_call_inventory"
    if baseline:
        notes.update(expand(INITIAL))
    else:
        links[111] = "timestamp.parse timestamp.format timestamp.received"
        links[988] += " timestamp.now"
        notes[111] = ("INTENTIONAL", "SentTime представляє той самий момент у UTC, LocalSentTime зберігає зміщення відправника. Без зони припускається UTC.")
        notes[617] = ("INTENTIONAL", "Зареєстрований оператор має MCC/MNC, Mode=auto-only. Немає публікації застарілої потужності сигналу.")
    nodes = list(defs(ast.parse(text)))
    assert {node.lineno for node, _, _ in nodes if isinstance(node, ast.FunctionDef)} == set(links)
    rows, classes = [], []
    oracle_hash = sha((HERE.parent / ORACLE).read_bytes())
    for node, name, parent in nodes:
        start, end = node.lineno, node.end_lineno
        if isinstance(node, ast.ClassDef):
            classes.append(dict(symbol=name, lineno=start, end_lineno=end,
                                members=[n for _, n, p in nodes if p == name]))
            continue
        assert calls[start] > 0, name
        indexes = set(range(start, end + 1))
        for inner, _, owner in nodes:
            if owner == name:
                indexes.difference_update(range(inner.lineno, inner.end_lineno + 1))
        evidence = []
        for symbol in links[start].split():
            assert len(symbols.get(symbol, [])) == 1, (name, symbol)
            evidence.append(symbols[symbol][0])
        status, note = notes.get(start, ("MATCH", ""))
        row = dict(zip(COLUMNS, [SCRIPT, name, start, end, end-start+1, len(indexes) if status != "GAP" else 0,
                   "PARTIAL" if status == "GAP" else "FULL", revision[:7], LEGACY,
                   sha(b"".join(src[start-1:end])), ORACLE, calls[start], oracle_hash,
                   ",".join(k for k, _ in evidence), ",".join(h for _, h in evidence), "native", "", note],
                   strict=True))
        row.update(python_oracles=ORACLE, symbol=name, lineno=start, end_lineno=end,
                   rust=[k for k, _ in evidence], status=status, reason=note,
                   scenarios=scenarios[start], unique_lines=len(indexes), visited_lines=sorted(lines & indexes))
        rows.append(row)
    assert len(rows) == 118 and len(classes) == 4 and len(src) == 1181
    assert sum(r["unique_lines"] for r in rows) == len(set().union(*[
        set(range(r["from"], r["through"] + 1)) for r in rows]))
    groups = {g: {key: values[key] for key in ("inputs", "methods", "signals", "stats", "invocations")}
              for g, values in data["groups"].items()}
    summary = dict(classes=len(classes), functions=len(rows), source_lines=len(src), traced_lines=len(lines),
                   unique_method_lines=sum(r["unique_lines"] for r in rows), counted=sum(r["counted"] for r in rows),
                   functions_by_status=Counter(r["status"] for r in rows),
                   case_count=len(cases), identical=sum(row["identical"] for row in cases),
                   cases_by_status=Counter(row["status"] for row in cases))
    result = dict(source_sha256=LEGACY, target_revision=revision, binary_sha256=data["program"],
                  mm_sha256=MM, private=True, physical="NOT_RUN", qemu=data["qemu"],
                  reference_trace_sha256=sha(raw.read_bytes()), normalized_sha256=review,
                  oracle_sha256=oracle_hash, provider_sha256=sha((HERE / "tests/owner_diff_provider.py").read_bytes()),
                  ignored=["unique MM path epoch", "instance and child sequence", "actual wall time within 30 s",
                           "unordered interface, feature, emergency number and facility lists"],
                  classes=classes, methods=rows, cases=cases, contract=doc, groups=groups, summary=summary)
    target.mkdir(parents=True, exist_ok=False)
    (target / "mapping.json").write_text(json.dumps(result, sort_keys=True, indent=2, ensure_ascii=False) + "\n")
    as_table(target / "mapping.tsv", COLUMNS, rows)
    as_table(target / "gaps.tsv", GAPS, (r for r in rows if r["verdict"] != "FULL"))
    print(json.dumps(dict(**summary, fingerprint=review, qemu=data["qemu"]), sort_keys=True))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("test assertions are required")
    parser = argparse.ArgumentParser()
    parser.add_argument("revision")
    parser.add_argument("log", type=Path)
    parser.add_argument("target", type=Path)
    args = parser.parse_args()
    build(args.revision, args.log, args.target)
