"""Static check of a Script Runner script, run by the environment's interpreter.

Reads one JSON request on stdin:

    {"source", "filename", "api_source", "prefix", "var_function",
     "filename_functions", "var_names": [..] or null}

and prints a JSON list of issues: [{"line", "severity", "message"}].

Scope, all decidable without running anything:
- syntax errors (they mask everything else, so they are reported alone);
- calls spelled with the API prefix that the API does not define (typos);
- literal board-variable names that are not in the loaded .def;
- `${...}` templates in filenames, which scripts do not expand (f-strings do);
- time.sleep(), which blocks without Pause, progress or a line highlight.
A computed name is never reported: only literals are checked.
"""

import ast
import json
import sys


def _api_names(api_source):
    for node in ast.parse(api_source).body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == "__all__" for t in node.targets
        ):
            return set(ast.literal_eval(node.value))
    return set()


def _defined_names(tree):
    names = set()
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            names.add(node.name)
        elif isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
            names.add(node.id)
    return names


def _callee(func):
    if isinstance(func, ast.Name):
        return func.id
    if isinstance(func, ast.Attribute):
        return func.attr
    return None


def _template_issue(arg):
    """Message for a `${...}` filename, or None."""
    parts = arg.values if isinstance(arg, ast.JoinedStr) else [arg]
    for i, part in enumerate(parts):
        if not (isinstance(part, ast.Constant) and isinstance(part.value, str)):
            continue
        if "${" in part.value:
            return "${...} is not expanded in scripts - use an f-string: f\"name_{x:.2f}\""
        following = parts[i + 1] if i + 1 < len(parts) else None
        if part.value.endswith("$") and isinstance(following, ast.FormattedValue):
            return "'$' before {...} ends up in the filename - f-strings use {x}, not ${x}"
    return None


def check(request):
    source = request["source"]
    try:
        tree = ast.parse(source, request.get("filename") or "<script>")
    except SyntaxError as exc:
        return [{"line": exc.lineno or 1, "severity": "error", "message": f"syntax error: {exc.msg}"}]

    prefix = request["prefix"]
    var_function = request["var_function"]
    filename_functions = set(request.get("filename_functions") or ())
    api = _api_names(request["api_source"])
    own = _defined_names(tree)
    known_vars = request.get("var_names")
    known_vars = set(known_vars) if known_vars is not None else None

    time_modules, sleep_names = set(), set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            time_modules.update(a.asname or a.name for a in node.names if a.name == "time")
        elif isinstance(node, ast.ImportFrom) and node.module == "time":
            sleep_names.update(a.asname or a.name for a in node.names if a.name == "sleep")

    issues = []

    def add(node, severity, message):
        issues.append({"line": node.lineno, "severity": severity, "message": message})

    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        func = node.func
        name = _callee(func)
        if name is None:
            continue
        first = node.args[0] if node.args else None

        if (
            isinstance(func, ast.Name)
            and name.startswith(prefix)
            and name not in api
            and name not in own
        ):
            add(node, "error", f"unknown function '{name}'")

        if (
            name == var_function
            and known_vars is not None
            and isinstance(first, ast.Constant)
            and isinstance(first.value, str)
            and first.value not in known_vars
        ):
            add(node, "error", f"unknown variable '{first.value}' (not in the loaded .def)")

        if name in filename_functions and first is not None:
            message = _template_issue(first)
            if message:
                add(node, "error", message)

        is_sleep = (isinstance(func, ast.Name) and name in sleep_names) or (
            isinstance(func, ast.Attribute)
            and name == "sleep"
            and isinstance(func.value, ast.Name)
            and func.value.id in time_modules
        )
        if is_sleep:
            add(
                node,
                "warning",
                f"time.sleep() cannot be paused and shows no progress - use {prefix}wait_ms()",
            )

    unique = {(i["line"], i["message"]): i for i in issues}
    return sorted(unique.values(), key=lambda i: (i["line"], i["message"]))


def main():
    request = json.loads(sys.stdin.buffer.read().decode("utf-8"))
    sys.stdout.write(json.dumps(check(request)))


if __name__ == "__main__":
    main()
