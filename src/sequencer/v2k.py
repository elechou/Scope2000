"""Scope2000 Script Runner API for Viewer2000 devices.

Every name here starts with ``v2k_`` and is available in a script without an
import. ``from v2k import *`` at the top of a script is optional: it only lets
editors such as VS Code find these definitions (Scope2000 keeps a copy of
this file next to the workspace script for that).

Device variables are handles. ``amp = v2k_var("injAmp")`` checks the name
against the device's descriptor catalog once — an unknown name stops the run
on that line, before anything is written — and then ``amp.write(1.0)`` /
``amp.read()``. Only parameter variables are writable (``amp.writable``).
Script values (loop counters, constants, statistics) stay plain Python.

Every call blocks until it is done. ABORT, Pause and the editor's line
highlight act at each call into this module; a long pure-Python computation
is still abortable (Scope2000 ends the process), it just shows no progress.
"""

import numbers as _numbers
import time as _time

try:
    from _script_host import call as _call
    from _script_host import notify as _notify
    from _script_host import release as _release
except ImportError:
    raise ImportError(
        "v2k is provided by the Scope2000 Script Runner; "
        "run this script from the Script Runner window"
    ) from None

__all__ = [
    "v2k_step",
    "v2k_wait_ms",
    "v2k_elapsed_s",
    "v2k_confirm",
    "v2k_abort",
    "v2k_on_abort",
    "v2k_notice",
    "v2k_warn",
    "v2k_connected",
    "v2k_system_running",
    "v2k_var",
    "v2k_read",
    "v2k_wave_prescaler",
    "v2k_wave_record_pts",
    "v2k_capture",
    "v2k_set_data_dir",
    "v2k_data_dir",
    "v2k_log_run",
    "v2k_timestamp",
]


def _number(value, what):
    if isinstance(value, bool) or not isinstance(value, _numbers.Real):
        raise TypeError(f"{what} expects a number, got {type(value).__name__}")
    value = float(value)
    if value != value or value in (float("inf"), float("-inf")):
        raise ValueError(f"{what} expects a finite number, got {value}")
    return value


def _integer(value, what):
    number = _number(value, what)
    if not number.is_integer():
        raise ValueError(f"{what} expects a whole number, got {value}")
    return int(number)


def _text(value, what):
    if not isinstance(value, str):
        raise TypeError(f"{what} expects a string, got {type(value).__name__}")
    return value


# ---- Flow and progress ----


def v2k_step(name: str) -> None:
    """Start a named step: one experiment unit, e.g. ``f"{freq} Hz plant r{r}"``.

    Shows as ``[i] name`` in the status bar and the step list, logs a console
    Notice, and the editor keeps this line marked as the current step.
    """
    _call("step", name=_text(name, "v2k_step"))


def v2k_wait_ms(ms: float) -> None:
    """Block for ``ms`` milliseconds. Pausable and abortable; the editor shows
    a progress line and the status bar counts down the time left."""
    _call("wait_ms", ms=_number(ms, "v2k_wait_ms"))


def v2k_elapsed_s() -> float:
    """Seconds since the run started."""
    return _call("elapsed_s")


def v2k_confirm(message: str) -> None:
    """Suspend the script until the operator clicks Continue in the banner
    above the editor. "Abort run" there aborts. No timeout."""
    _call("confirm", message=_text(message, "v2k_confirm"))


def v2k_abort(message: str):
    """Fail the run here and execute the on_abort writes. Cannot be caught:
    Scope2000 ends the script process."""
    _call("abort", message=str(message))
    raise SystemExit(1)  # not reached


def v2k_on_abort(writes) -> None:
    """Declare the writes executed, in this order, when the run aborts for any
    reason (ABORT button, v2k_abort(), an error, a failed save, disconnect).
    The writes are staged in this order and applied in one parameter commit.
    Never executed after a clean finish. Declare it first thing::

        v2k_on_abort([(amp, 0.0), (mode, 0), (freeze, 0)])
    """
    pairs = []
    for item in writes:
        try:
            var, value = item
        except (TypeError, ValueError):
            raise TypeError('v2k_on_abort expects [(v2k_var("name"), value), ...]') from None
        if not isinstance(var, Var):
            raise TypeError("v2k_on_abort: each entry starts with a v2k_var(...) handle")
        if not var.writable:
            raise ValueError(f"v2k_on_abort: '{var.name}' is not a parameter (read-only)")
        pairs.append([var.name, _number(value, "v2k_on_abort")])
    _call("on_abort", writes=pairs)


def v2k_notice(message) -> None:
    """Console Notice (also shown in the main status bar). print() logs Info."""
    _notify("log", level="notice", text=str(message))


def v2k_warn(message) -> None:
    """Console warning."""
    _notify("log", level="warn", text=str(message))


# ---- Device ----


def v2k_connected() -> bool:
    """Scope2000 is connected to the device."""
    return _call("connected")


def v2k_system_running() -> bool:
    """The user system is RUNNING."""
    return _call("system_running")


class Var:
    """A device variable from the descriptor catalog. Create it with
    ``v2k_var("name")``."""

    __slots__ = ("name", "writable")

    def __init__(self, name, writable=False):
        self.name = name
        # Parameters are writable; every other variable is read-only.
        self.writable = writable

    def __repr__(self):
        return f"v2k_var({self.name!r})"

    def write(self, value) -> None:
        """Write the parameter (converted to its wire type) and wait until the
        device has committed it. Writing a read-only variable aborts the run."""
        _call("write", name=self.name, value=_number(value, f"{self.name}.write"))

    def read(self) -> float:
        """The value on the device now: one fresh read request. To read
        several variables, use ``v2k_read(...)`` so they share a request. Too
        slow for fast signals — use capture statistics."""
        return _call("read", name=self.name)

    def wait_range_ms(self, lo, hi, timeout_ms) -> bool:
        """Poll (about 20 Hz) until ``lo <= value <= hi``. Returns False on
        timeout instead of aborting."""
        return _call(
            "wait_range_ms",
            name=self.name,
            lo=_number(lo, "wait_range_ms"),
            hi=_number(hi, "wait_range_ms"),
            timeout_ms=_number(timeout_ms, "wait_range_ms"),
        )


def v2k_var(name: str) -> Var:
    """Handle to the device variable ``name``: the descriptor name, character
    for character. An unknown name aborts the run on this line."""
    info = _call("var", name=_text(name, "v2k_var"))
    return Var(name, bool(info["writable"]))


def v2k_read(*vars):
    """Read several device variables together, in as few read requests as
    possible (one request carries up to 32 variables).

    Accepts either:
    - a ``dict`` mapping keys to ``v2k_var(...)`` handles -> returns a ``dict``
      with the same keys and live ``float`` values::

          snap = v2k_read({k: v[k] for k in CHECKS})

    - a sequence/iterable of handles, or multiple handle arguments -> returns
      a ``list[float]`` in the same order::

          a, b, c = v2k_read(va, vb, vc)
          values = v2k_read([v[k] for k in CHECKS])
    """
    if not vars:
        raise TypeError(
            "v2k_read expects one or more v2k_var(...) handles, an iterable of handles, or a dict"
        )
    if len(vars) == 1:
        arg = vars[0]
        if isinstance(arg, dict):
            if not arg:
                return {}
            keys = list(arg.keys())
            handles = list(arg.values())
            for h in handles:
                if not isinstance(h, Var):
                    raise TypeError(
                        f"v2k_read dict values must be v2k_var(...) handles, got {type(h).__name__}"
                    )
            values = _call("read_many", names=[h.name for h in handles])
            return dict(zip(keys, values))
        if isinstance(arg, Var):
            handles = [arg]
        elif isinstance(arg, (str, bytes, bytearray)):
            raise TypeError(
                f"v2k_read expects v2k_var(...) handles, not {type(arg).__name__}"
            )
        else:
            try:
                handles = list(arg)
            except TypeError:
                raise TypeError(
                    f"v2k_read expects v2k_var(...) handles, got {type(arg).__name__}"
                ) from None
    else:
        handles = list(vars)

    if not handles:
        return []
    for h in handles:
        if not isinstance(h, Var):
            raise TypeError(
                f"v2k_read expects v2k_var(...) handles, got {type(h).__name__}"
            )
    return _call("read_many", names=[h.name for h in handles])


# ---- Wave capture ----


def v2k_wave_prescaler(prescaler: int) -> None:
    """Set the Wave panel's sampling prescaler (1..=10000): one sample every
    ``prescaler`` control ticks. A running acquisition restarts, exactly as
    when the field is edited by hand. The console reports the sample period."""
    _call("wave_prescaler", prescaler=_integer(prescaler, "v2k_wave_prescaler"))


def v2k_wave_record_pts(points: int) -> None:
    """Set the Wave panel's record length in points (1..=65535, and at most
    what the device's scope ring holds for the bound channels).
    Record duration = points x sample period."""
    _call("wave_record_pts", points=_integer(points, "v2k_wave_record_pts"))


class Channel:
    """Statistics of one variable in a capture: ``c[var].min()``."""

    __slots__ = ("_capture", "name", "_min", "_max", "_mean")

    def __init__(self, capture, name, stats):
        self._capture = capture
        self.name = name
        self._min, self._max, self._mean = stats

    def min(self) -> float:
        return self._stat(self._min)

    def max(self) -> float:
        return self._stat(self._max)

    def mean(self) -> float:
        return self._stat(self._mean)

    def _stat(self, value):
        # An empty view must not let a gate pass on a made-up number.
        if value is None:
            raise ValueError(f"'{self.name}' has no samples — is the acquisition running?")
        return value

    def values(self) -> list:
        """Every sample of this channel (fetched from Scope2000 on demand)."""
        return _call("capture_data", id=self._capture._id, channel=self.name)


class Capture:
    """What the Wave view showed at the moment of ``v2k_capture()``."""

    def __init__(self, reply):
        self._id = reply["id"]
        # Samples actually captured, and the measured record length in s.
        self.samples = reply["samples"]
        self.duration = reply["duration"]
        self._stats = reply["stats"]

    def __del__(self):
        try:
            _release(self._id)
        except Exception:
            pass

    @property
    def channels(self) -> list:
        """Names of the captured variables (the Time Series pane contents)."""
        return sorted(self._stats)

    def __getitem__(self, var) -> Channel:
        if not isinstance(var, Var):
            raise TypeError("index a capture with a v2k_var(...) handle")
        stats = self._stats.get(var.name)
        if stats is None:
            _call(
                "fail",
                message=f"'{var.name}' was not a capture channel — add it to a Time Series pane",
            )
            raise SystemExit(1)  # not reached
        return Channel(self, var.name, stats)

    def times(self) -> list:
        """Sample times in seconds (fetched from Scope2000 on demand)."""
        return _call("capture_data", id=self._id, channel=None)

    def save_csv(self, name: str) -> str:
        """Write this capture to ``<data dir>/<name>.csv`` and return the full
        path. ``name`` is relative (subfolders allowed, no ``..``); ``.csv`` is
        added when missing. Build it with an f-string. A failed write aborts
        the run."""
        return _call("save_csv", id=self._id, name=_text(name, "save_csv"))


def v2k_capture() -> Capture:
    """Snapshot the Wave view as it is right now. Starts nothing, waits for
    nothing, changes no setting — *when* to grab is the script's job
    (``v2k_wait_ms`` at least one full record after changing anything).
    Writes no file: call ``.save_csv(name)`` on the result."""
    return Capture(_call("capture"))


# ---- Output ----


def v2k_set_data_dir(path: str) -> None:
    """Folder for capture CSVs and run_log.csv (relative = the script's
    project folder). Default ``<project>/captures``."""
    _call("set_data_dir", path=_text(path, "v2k_set_data_dir"))


def v2k_data_dir() -> str:
    """The folder captures are written to."""
    return _call("data_dir")


def v2k_log_run(**fields) -> int:
    """Append one row to ``<data dir>/run_log.csv`` and return its run_id.
    ``run_id`` and ``time`` columns are added; keep the same fields, in the
    same order, for the whole file::

        v2k_log_run(freq=freq, mode="plant", min_iu=c[iu].min())
    """
    row = []
    for key, value in fields.items():
        if isinstance(value, bool) or not isinstance(value, _numbers.Real):
            value = str(value)
        else:
            value = float(value)
        row.append([key, value])
    return _call("log_run", fields=row)


def v2k_timestamp() -> str:
    """Local time as ``YYYYMMDD_HHMMSS``, for filenames."""
    return _time.strftime("%Y%m%d_%H%M%S")
