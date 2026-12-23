#!/usr/bin/env python3
"""Checks the plugin link contract without any library: python3 -I check.py

1. demo.manifest.json against manifest.schema.json, and that broken manifests are refused by it.
2. Every message in transcripts/ against messages.schema.json (placeholders replaced by a valid value).
3. Each transcript as a conversation: ids unique per connection and answered once, names known to the manifest,
   nothing but hello/manifest/welcome before an active welcome, deltas only while subscribed.
"""
import base64, json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
KNOWN = {"$schema", "title", "description", "$defs", "type", "required", "additionalProperties", "properties", "propertyNames",
         "maxProperties", "const", "enum", "pattern", "minLength", "maxLength", "minimum", "maximum", "exclusiveMinimum", "minItems",
         "maxItems", "uniqueItems", "items", "$ref", "allOf", "oneOf", "if", "then", "else", "default"}
IS = {"object": lambda v: isinstance(v, dict), "array": lambda v: isinstance(v, list), "string": lambda v: isinstance(v, str),
      "boolean": lambda v: isinstance(v, bool), "null": lambda v: v is None,
      "number": lambda v: isinstance(v, (int, float)) and not isinstance(v, bool),
      "integer": lambda v: isinstance(v, int) and not isinstance(v, bool)}


def problems(s, v, root, at="$"):
    if s is True: return []
    if s is False: return [f"{at}: not allowed"]
    unknown = set(s) - KNOWN
    if unknown: raise SystemExit(f"check.py doesn't know the schema keys {unknown}")
    out = []
    if "$ref" in s:
        t = root
        for p in s["$ref"][2:].split("/"): t = t[p]
        out += problems(t, v, root, at)
    if "type" in s:
        ts = s["type"] if isinstance(s["type"], list) else [s["type"]]
        if not any(IS[t](v) for t in ts): return out + [f"{at}: must be {'/'.join(ts)}"]
    if "const" in s and (v != s["const"] or type(v) is not type(s["const"])): out.append(f"{at}: must be {s['const']!r}")
    if "enum" in s and v not in s["enum"]: out.append(f"{at}: {v!r} is none of {s['enum']}")
    if isinstance(v, str):
        if "pattern" in s and not re.search(s["pattern"], v): out.append(f"{at}: {v!r} doesn't match {s['pattern']}")
        if len(v) < s.get("minLength", 0) or len(v) > s.get("maxLength", 1 << 30): out.append(f"{at}: length {len(v)}")
    if IS["number"](v):
        if v < s.get("minimum", v) or v > s.get("maximum", v) or ("exclusiveMinimum" in s and v <= s["exclusiveMinimum"]): out.append(f"{at}: {v} out of range")
    if isinstance(v, list):
        if len(v) < s.get("minItems", 0) or len(v) > s.get("maxItems", 1 << 30): out.append(f"{at}: {len(v)} items")
        if s.get("uniqueItems") and len({json.dumps(x) for x in v}) != len(v): out.append(f"{at}: the same item twice")
        if "items" in s:
            for i, x in enumerate(v): out += problems(s["items"], x, root, f"{at}[{i}]")
    if isinstance(v, dict):
        for r in s.get("required", []):
            if r not in v: out.append(f"{at}: {r} is missing")
        if len(v) > s.get("maxProperties", 1 << 30): out.append(f"{at}: too many entries")
        for k, x in v.items():
            if "propertyNames" in s: out += problems(s["propertyNames"], k, root, f"{at}.{k} (name)")
            if k in s.get("properties", {}): out += problems(s["properties"][k], x, root, f"{at}.{k}")
            elif "additionalProperties" in s: out += problems(s["additionalProperties"], x, root, f"{at}.{k}")
    for a in s.get("allOf", []): out += problems(a, v, root, at)
    if "oneOf" in s:
        r = [problems(a, v, root, at) for a in s["oneOf"]]
        n = sum(1 for x in r if not x)
        if n != 1: out.append(f"{at}: fits {n} forms instead of one" + ("" if n else f"; closest: {min(r, key=len)}"))
    if "if" in s:
        out += problems(s["then"] if not problems(s["if"], v, root, at) else s.get("else", True), v, root, at)
    return out


def load(name):
    with open(os.path.join(HERE, name), encoding="utf-8") as f: return json.load(f)


FILL = {"$num": 1, "$str": "x", "$any": None, "$sha": "0" * 64, "$now": 1, "$rev": 1, "$last": 1}


def concrete(v, manifest):
    if isinstance(v, str) and v.startswith("$"):
        if v == "$manifest": return manifest
        m = re.fullmatch(r"\$uuid(\d+)", v)
        return f"00000000-0000-4000-8000-{int(m[1]):012d}" if m else FILL[v]
    if isinstance(v, list): return [concrete(x, manifest) for x in v]
    if isinstance(v, dict): return {k: concrete(x, manifest) for k, x in v.items()}
    return v


def conversation(name, lines, man):
    """The order rules of the contract. Returns a list of problems."""
    out, state, ids, answered, subscribed, streams = [], {}, {}, set(), set(), set()
    names = {**man["values"], **man["triggers"], **man["holds"]}
    if not lines or lines[0].get("dir") != "#" or not lines[0].get("sides"): out.append("line 1 must be the note with its sides")
    for n, l in enumerate(lines, 1):
        def bad(t): out.append(f"line {n}: {t}")
        d = l["dir"]
        if d == "!":
            if l.get("side") not in ("plugin", "host", "both"): bad("no side")
            if l["do"] == "disconnect":
                state, ids, answered, subscribed, streams = {}, {}, set(), set(), set()
            continue
        if d == "#": continue
        for m in [l["msg"]] if "msg" in l else l["any_order"]:
            i = m.get("instance")
            if d == ">":
                op = m["op"]
                if op == "welcome":
                    state[i] = m["status"]; continue
                if m["id"] in ids: bad(f"id {m['id']} is used twice")
                ids[m["id"]] = m
                if op != "manifest" and state.get(i) != "active" and not i.startswith("0"): bad(f"{op} before the instance is active")
                if op == "unsubscribe": subscribed.discard(i)
            else:
                ev = m["ev"]
                if ev == "hello":
                    if i in state: bad("a second hello on this connection")
                    state[i] = "hello"
                elif ev in ("ok", "error"):
                    q = ids.get(m["id"])
                    if not q: bad(f"answer to the unknown id {m['id']}"); continue
                    if m["id"] in answered: bad(f"id {m['id']} is answered twice")
                    answered.add(m["id"])
                    if q["instance"] != i: bad("the answer names another instance")
                    if ev == "ok":
                        if q["op"] == "subscribe": subscribed.add(i)
                        if q["op"] in ("subscribe", "get_state", "set", "trigger", "hold", "call") and "rev" not in m: bad(f"ok for {q['op']} without rev")
                        if q["op"] == "stream": streams.add((i, q["name"]))
                        if q["op"] == "unstream": streams.discard((i, q["name"]))
                        for k in m.get("values", {}):
                            if k not in names or k in man["triggers"]: bad(f"unknown value {k}")
                elif ev == "delta":
                    if i not in subscribed: bad("a delta without a subscription")
                    for k in m["set"]:
                        if k not in names or k in man["triggers"]: bad(f"unknown value {k}")
                    for k in m.get("text", {}):
                        if names[k].get("type") not in ("int", "number"): bad(f"text for {k}, which is no number")
                elif ev == "stream":
                    if (i, m["name"]) not in streams: bad("a stream nobody asked for")
                    s = man["streams"].get(m["name"], {})
                    if s.get("type") == "bins" and len(base64.b64decode(m["v"], validate=True)) != s["len"]: bad(f"{m['name']} hasn't {s['len']} bytes")
                elif ev == "bye": state.pop(i, None)
                if ev in ("delta", "event", "stream") and state.get(i) != "active": bad(f"{ev} before the instance is active")
    open_ = set(ids) - answered
    if open_: out.append(f"never answered: {sorted(open_)}")
    return out


def main():
    ms, ls, man = load("manifest.schema.json"), load("messages.schema.json"), load("demo.manifest.json")
    fails = [f"demo.manifest.json {p}" for p in problems(ms, man, ms)]
    broken = {
        "kind with a capital": {"kind": "org.Example.demo"}, "manifest 2": {"manifest": 2}, "unknown key": {"extra": 1},
        "number without range": {"values": {"a": {"type": "number"}}}, "name with a dot": {"values": {"a.b": {"type": "bool"}}},
        "list to automate": {"values": {"a": {"type": "list", "of": {"type": "bool"}, "maxLen": 4, "automate": True}}},
        "readOnly and automate": {"values": {"a": {"type": "bool", "automate": True, "readOnly": True}}},
        "choice without options": {"values": {"a": {"type": "choice"}}}, "command without class": {"commands": {"a": {}}},
        "anchor without unit": {"streams": {"a": {"type": "anchor"}}}, "wave as an argument": {"commands": {"a": {"class": "read", "args": {"w": {"type": "wave"}}}}},
        "bins without max": {"streams": {"a": {"type": "bins", "len": 8, "min": 0}}}, "bins too long": {"streams": {"a": {"type": "bins", "len": 1025, "min": 0, "max": 1}}},
        "bins as a value": {"values": {"a": {"type": "bins", "len": 8, "min": 0, "max": 1}}},
        "wave with 3 channels": {"values": {"a": {"type": "wave", "columns": 8, "channels": 3}}},
    }
    for what, change in broken.items():
        if not problems(ms, {**man, **change}, ms): fails.append(f"manifest.schema.json accepts a manifest with: {what}")
    folder, n = os.path.join(HERE, "transcripts"), 0
    for name in sorted(os.listdir(folder)):
        if not name.endswith(".jsonl"): continue
        with open(os.path.join(folder, name), encoding="utf-8") as f: lines = [json.loads(l) for l in f if l.strip()]
        for i, l in enumerate(lines, 1):
            for m in [l["msg"]] if "msg" in l else l.get("any_order", []):
                n += 1
                if m.get("op") == "dance": continue  # 07-set-errors: an op nobody knows
                form = {"$ref": "#/$defs/host" if l["dir"] == ">" else "#/$defs/plugin"}
                fails += [f"{name} line {i}: {p}" for p in problems(form, concrete(m, man), ls)]
        fails += [f"{name} {p}" for p in conversation(name, lines, man)]
    print("\n".join(fails) or f"OK: {n} messages, {len(broken)} broken manifests refused")
    return 1 if fails else 0


sys.exit(main())
