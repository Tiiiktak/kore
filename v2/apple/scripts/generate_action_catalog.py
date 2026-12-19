#!/usr/bin/env python3
"""Generate KoreActionCatalog+Generated.swift from a Rex `client.inspect` dump.

Usage:
    python3 v2/apple/scripts/generate_action_catalog.py INSPECT_JSON [OUT_SWIFT]

INSPECT_JSON is the JSON that `client.inspect` returns for the Rex Mac client
(only its `actions` array is read; the `client` object is ignored so no device
label or id reaches the generated file). OUT_SWIFT defaults to
Sources/KoreWorkbench/KoreActionCatalog+Generated.swift next to this script.

Standard library only. The output is deterministic, so rerunning it on the
same input produces no diff.
"""

import json
import os
import sys

ACTION_KEYS = {"name", "kind", "title", "category", "keywords", "description", "args", "repeats"}
SCHEMA_KEYS = {"type", "properties", "required", "minProperties", "additionalProperties"}
PROPERTY_KEYS = {"type", "description", "enum", "minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"}
JSON_TYPES = {"null", "boolean", "integer", "number", "string", "array", "object"}


def swift_string(value):
    out = ['"']
    for ch in value:
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\t":
            out.append("\\t")
        elif ch == "\r":
            out.append("\\r")
        elif ord(ch) < 0x20:
            out.append("\\u{%x}" % ord(ch))
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def swift_number(value):
    if isinstance(value, bool):
        raise ValueError("boolean where a number was expected")
    if isinstance(value, int):
        return str(value)
    if float(value).is_integer():
        return str(int(value))
    return repr(float(value))


def swift_types(types):
    if isinstance(types, str):
        types = [types]
    for t in types:
        if t not in JSON_TYPES:
            raise ValueError("unknown JSON type %r" % t)
    return "[" + ", ".join("." + t for t in types) + "]"


def swift_property(name, prop):
    extra = set(prop) - PROPERTY_KEYS
    if extra:
        raise ValueError("property %s has unsupported schema keys %s" % (name, sorted(extra)))
    parts = ["name: " + swift_string(name)]
    if "type" in prop:
        parts.append("types: " + swift_types(prop["type"]))
    if "enum" in prop:
        values = prop["enum"]
        if not all(isinstance(v, str) for v in values):
            raise ValueError("property %s has a non-string enum" % name)
        parts.append("enumValues: [" + ", ".join(swift_string(v) for v in values) + "]")
    for key in ("minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"):
        if key in prop:
            parts.append(key + ": " + swift_number(prop[key]))
    if "description" in prop:
        parts.append("description: " + swift_string(prop["description"]))
    return "KoreArgProperty(" + ", ".join(parts) + ")"


def swift_schema(schema):
    extra = set(schema) - SCHEMA_KEYS
    if extra:
        raise ValueError("args schema has unsupported keys %s" % sorted(extra))
    if schema.get("type", "object") != "object":
        raise ValueError("args schema is not an object schema")
    props = schema.get("properties", {})
    lines = ["KoreArgsSchema("]
    lines.append("            properties: [")
    for name in props:
        lines.append("                " + swift_property(name, props[name]) + ",")
    lines.append("            ],")
    tail = []
    tail.append("            required: [" + ", ".join(swift_string(r) for r in schema.get("required", [])) + "]")
    if "minProperties" in schema:
        tail.append("            minProperties: " + swift_number(schema["minProperties"]))
    if "additionalProperties" in schema:
        if not isinstance(schema["additionalProperties"], bool):
            raise ValueError("additionalProperties must be a boolean")
        tail.append("            additionalProperties: " + ("true" if schema["additionalProperties"] else "false"))
    lines.append(",\n".join(tail))
    lines.append("        )")
    return "\n".join(lines)


def swift_action(action):
    extra = set(action) - ACTION_KEYS
    if extra:
        raise ValueError("action %s has unsupported keys %s" % (action.get("name"), sorted(extra)))
    parts = ["        name: " + swift_string(action["name"])]
    parts.append("        kind: ." + action["kind"])
    for key in ("title", "category", "keywords", "description"):
        if key in action:
            parts.append("        %s: %s" % (key, swift_string(action[key])))
    if "args" in action:
        parts.append("        args: " + swift_schema(action["args"]))
    if action.get("repeats"):
        parts.append("        repeats: true")
    return "    a.append(KoreActionInfo(\n" + ",\n".join(parts) + "\n    ))"


def main(argv):
    if len(argv) not in (2, 3):
        sys.stderr.write(__doc__)
        return 2
    with open(argv[1], encoding="utf-8") as fh:
        actions = json.load(fh)["actions"]
    here = os.path.dirname(os.path.abspath(__file__))
    out_path = argv[2] if len(argv) == 3 else os.path.join(
        here, "..", "Sources", "KoreWorkbench", "KoreActionCatalog+Generated.swift")
    names = [a["name"] for a in actions]
    if len(set(names)) != len(names):
        raise ValueError("duplicate action names")
    for a in actions:
        if a.get("kind") not in ("client", "lua", "block"):
            raise ValueError("action %s has unknown kind %r" % (a["name"], a.get("kind")))

    body = "\n".join(swift_action(a) for a in actions)
    body = "\n".join(("    " + line) if line else line for line in body.split("\n"))
    text = (
        "// Generated by v2/apple/scripts/generate_action_catalog.py from the actions\n"
        "// the Rex 1.0.1 Mac client reports through client.inspect. Do not edit;\n"
        "// rerun the script instead.\n"
        "\n"
        "extension KoreActionCatalog {\n"
        "    /// Number of actions in the Rex 1.0.1 Mac client's list.\n"
        "    public static let rexMacActionCount = %d\n"
        "\n"
        "    /// The Rex 1.0.1 Mac client's actions, in the order Rex lists them.\n"
        "    static func rexMacActions() -> [KoreActionInfo] {\n"
        "        var a: [KoreActionInfo] = []\n"
        "        a.reserveCapacity(%d)\n"
        "%s\n"
        "        return a\n"
        "    }\n"
        "}\n"
    ) % (len(actions), len(actions), body)
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write(text)
    print("wrote %d actions to %s" % (len(actions), os.path.relpath(out_path)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
