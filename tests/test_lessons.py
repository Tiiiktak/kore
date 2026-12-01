#!/usr/bin/env python3
"""docs/LESSONS.md may only claim what a test proves: every entry needs a Test: line that
points at a real test function."""

import ast
import os
import re

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DOC = os.path.join(ROOT, "docs", "LESSONS.md")


def entries():
    txt = open(DOC, encoding="utf-8").read()
    body = txt.split("\n## ", 1)[1]
    for chunk in ("## " + c for c in body.split("\n## ")):
        yield chunk


def test_every_lesson_has_all_fields_and_a_real_test():
    n = 0
    for e in entries():
        head = e.splitlines()[0]
        for f in ("Symptom", "Cause", "Rule", "Test"):
            assert f"**{f}:**" in e, f"{head}: missing **{f}:**"
        m = re.search(r"\*\*Test:\*\*\s*(\S+)::(\w+)", e)
        assert m, f"{head}: Test must look like path/to/test_x.py::test_name"
        path, name = m.groups()
        full = os.path.join(ROOT, path)
        assert os.path.isfile(full), f"{head}: {path} does not exist"
        funcs = {n_.name for n_ in ast.walk(ast.parse(open(full, encoding="utf-8").read()))
                 if isinstance(n_, (ast.FunctionDef, ast.AsyncFunctionDef))}
        assert name in funcs, f"{head}: {path} has no function {name}"
        n += 1
    assert n >= 5
