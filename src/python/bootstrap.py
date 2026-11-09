"""Script Runner bootstrap: runs one user script under the host application.

Started by the host as

    python -I -B -u -X utf8 bootstrap.py <api_module> <api_path> <script_path>

stdin/stdout carry the JSON-lines protocol (see process.rs). Before any user
code runs, the real stdout is moved onto stderr so neither print() nor a C
extension can write into the protocol stream; print() itself is forwarded to
the host console line by line.

The host owns every safety decision: it answers requests, records failures
and ends this process to abort. Nothing here has to cooperate for ABORT to
work.
"""

import builtins
import importlib.util
import json
import os
import sys
import threading
import traceback
import types

_ERROR_TYPES = {
    "ValueError": ValueError,
    "TypeError": TypeError,
    "KeyError": KeyError,
    "TimeoutError": TimeoutError,
    "RuntimeError": RuntimeError,
}


def _norm(path):
    return os.path.normcase(os.path.abspath(path))


class _Channel:
    """Request/reply channel to the host. Thread-safe."""

    def __init__(self, rpc_in, rpc_out, script_path):
        self._in = rpc_in
        self._out = rpc_out
        self._lock = threading.RLock()
        self._next_id = 0
        self._released = []
        self.script = _norm(script_path)

    def line(self):
        """Line of the innermost frame that is executing the user script."""
        frame = sys._getframe(1)
        while frame is not None:
            if _norm(frame.f_code.co_filename) == self.script:
                return frame.f_lineno
            frame = frame.f_back
        return None

    def _write(self, message):
        data = json.dumps(message, ensure_ascii=False).encode("utf-8")
        self._out.write(data + b"\n")
        self._out.flush()

    def call(self, op, **args):
        line = self.line()
        with self._lock:
            self._next_id += 1
            request_id = self._next_id
            message = {"id": request_id, "op": op, "line": line, "args": args}
            if self._released:
                message["release"], self._released = self._released, []
            self._write(message)
            raw = self._in.readline()
        if not raw:
            # The host closed the channel: it is ending this run.
            os._exit(1)
        reply = json.loads(raw)
        if reply.get("id") != request_id:
            os._exit(1)
        if "err" in reply:
            raise _ERROR_TYPES.get(reply.get("type"), RuntimeError)(reply["err"])
        return reply.get("ok")

    def notify(self, op, **fields):
        line = self.line()
        with self._lock:
            self._write({**fields, "op": op, "line": line})

    def report_failure(self, message, line, trace):
        with self._lock:
            self._write({"op": "fail", "line": line, "message": message, "trace": trace})

    def release(self, handle):
        # No I/O here: this runs from __del__, possibly in the middle of
        # another call. The ids ride along with the next request.
        self._released.append(handle)


class _ConsoleStream:
    """sys.stdout / sys.stderr replacement: one console line per text line."""

    encoding = "utf-8"
    errors = "replace"

    def __init__(self, channel, level):
        self._channel = channel
        self._level = level
        self._buffer = ""

    def write(self, text):
        if not isinstance(text, str):
            raise TypeError(f"write() argument must be str, not {type(text).__name__}")
        self._buffer += text
        while "\n" in self._buffer:
            line, self._buffer = self._buffer.split("\n", 1)
            self._channel.notify("log", level=self._level, text=line.rstrip("\r"))
        return len(text)

    def flush(self):
        if self._buffer:
            text, self._buffer = self._buffer, ""
            self._channel.notify("log", level=self._level, text=text)

    def isatty(self):
        return False

    def writable(self):
        return True


def _script_traceback(exc, script, internal):
    """(line, text) of `exc`, keeping only frames outside the runner itself."""
    frames = [
        frame
        for frame in traceback.extract_tb(exc.__traceback__)
        if _norm(frame.filename) not in internal
    ]
    line = None
    for frame in frames:
        if _norm(frame.filename) == script:
            line = frame.lineno
    text = "".join(traceback.format_list(frames))
    text += "".join(traceback.format_exception_only(type(exc), exc))
    return line, text.rstrip()


def main():
    api_name, api_path, script_path = sys.argv[1:4]

    # Take the protocol pipes before any user code can touch them.
    rpc_in = os.fdopen(os.dup(0), "rb")
    rpc_out = os.fdopen(os.dup(1), "wb")
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, 0)
    os.close(null)
    os.dup2(2, 1)

    channel = _Channel(rpc_in, rpc_out, script_path)
    sys.stdin = open(os.devnull, encoding="utf-8")
    sys.stdout = _ConsoleStream(channel, "info")
    sys.stderr = _ConsoleStream(channel, "warn")

    host = types.ModuleType("_script_host")
    host.call = channel.call
    host.notify = channel.notify
    host.release = channel.release
    sys.modules["_script_host"] = host

    spec = importlib.util.spec_from_file_location(api_name, api_path)
    api = importlib.util.module_from_spec(spec)
    sys.modules[api_name] = api
    spec.loader.exec_module(api)

    script = _norm(script_path)
    internal = {_norm(__file__), _norm(api_path)}
    sys.path.insert(0, os.path.dirname(os.path.abspath(script_path)))
    sys.argv = [script_path]
    namespace = {"__name__": "__main__", "__file__": script_path, "__builtins__": builtins}
    for name in getattr(api, "__all__", ()):
        namespace[name] = getattr(api, name)

    try:
        with open(script_path, encoding="utf-8-sig") as f:
            source = f.read()
        code = compile(source, script_path, "exec")
    except SyntaxError as exc:
        channel.report_failure(f"syntax error: {exc.msg}", exc.lineno, "")
        return 1

    try:
        exec(code, namespace)
    except SystemExit as exc:
        if exc.code in (None, 0):
            return 0
        line, trace = _script_traceback(exc, script, internal)
        channel.report_failure(f"sys.exit({exc.code!r})", line, trace)
        return 1
    except BaseException as exc:
        line, trace = _script_traceback(exc, script, internal)
        channel.report_failure(f"{type(exc).__name__}: {exc}", line, trace)
        return 1
    finally:
        sys.stdout.flush()
        sys.stderr.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
