# Scope2000

Scope2000 is the host application for the Viewer2000 rapid-control-prototyping
firmware. It provides parameter calibration, system commands, live monitoring,
triggered snapshots, waveform visualization, and CSV export.

## Project Scope

Scope2000 is the PC-side instrument for Viewer2000. It is not a firmware
flasher, device-specific motor-control wizard, or compatibility shell around
older protocols. Its first job is to exercise the Viewer2000 shared-interface
model through a real transport:

- enumerate firmware-published platform and user-variable descriptors at runtime;
- stage and commit parameter transactions atomically;
- send system commands and report command results;
- stream native `ScopeBlock` data for Live monitoring;
- drain triggered Snapshot captures with pre-trigger history;
- render waveforms, mark stream gaps, and export CSV.

The native Viewer2000 protocol is the design authority. Compatibility with
other firmware is provided by an out-of-process bridge that exposes the same
service model through a generic byte-stream transport. Compatibility code does
not participate in the native SCI or future EtherCAT hot paths.

## Repository Relationship

Viewer2000 and Scope2000 are intentionally separate repositories under the same
workspace parent:

```text
20260610_Viewer2000/
  Viewer2000/   firmware, wire spec, shared contracts, golden vectors
  Scope2000/    Rust/egui host application and protocol conformance tests
```

The firmware repository owns the protocol definition:

- `Viewer2000/docs/wire-spec.md`
- `Viewer2000/contracts/`
- `Viewer2000/contracts/vectors/`

Scope2000 mirrors the golden vectors under `tests/vectors/` and treats them as
conformance tests. When Viewer2000 changes the wire specification, update the
Viewer2000 spec and vectors first, then run `tools/sync-vectors.sh` here and
update the Rust codec and its exact contract-version check.

Viewer2000 discovers plain-C user variables from DWARF during the firmware
build and bakes their names, addresses, types, and access flags into the device.
Scope2000 receives those variables through the normal `ENUM` service. It does
not load a firmware `.out` file or parse DWARF at runtime; platform and baked
user descriptors follow the same native CAL/DAQ paths. The descriptor USER bit
keeps platform/system diagnostics in a separate collapsible section instead of
mixing them into the user variables of the Variable List. Struct members and
array indexes are both rendered hierarchically, for example `trace.err[0]` and
`offset[0]`.

## UI Architecture

Scope2000 provides dockable variable, controller, acquisition, blueprint,
selection, console, and waveform panels with persistent workspace layout. Its
runtime catalog, parameter traffic, system commands, bindings, and scope blocks
come exclusively from the native Viewer2000 service model through `V2kSource`.

The left panel stays visible and holds the project, system state, and Variable
Controller; the Wave, Selection, and Console panels collapse. Variables reach
the tables and plots from three places: a click on an empty table cell opens a
searchable picker, as does the + button of each pane in the Wave Layout list;
the floating Variable List offers the whole catalog for dragging; and a
Dataframe can collect every variable a pasted text mentions.

- **Variable Controller** lists variables to watch and tune. Clicking the value
  of a parameter opens a write popup with its write history; every other
  variable is read-only. The History Book keeps the last submitted parameter
  states as columns that can be edited, annotated, pinned, and re-applied for
  the selected rows in one parameter commit (at most 32 writes).
- **Dataframe** panes show live values in up to eight column pairs, each pane
  with its own auto-refresh switch, refresh interval and number format. It can
  briefly highlight values that change, like the Variable Controller does.

Controller rows and variables named in the CSV filename template refresh every
second. Each Dataframe refreshes at its own interval (0.1 s and up) while its
auto-refresh is on; its refresh button reads that table alone. A variable shown
in several tables changes in each at that table's pace. Connecting, parameter
writes and Controller edits refresh all tables. A periodic read that is still
unanswered holds back the next one, so a slow link skips refreshes instead of
queueing them.

Saving data writes up to three files with one name. `x.csv` holds the wave, in
the same format as a script's `save_csv()`. `x.vars.csv` has one line per table
and variable (`table,read_at,variable,value`): the tables as they are shown,
each value with the time it arrived from the device, plus a `Wave` line with the
arrival time of the wave. `x.png` is the optional screenshot. Existing files are
only replaced after a confirmation.

A variable that the connected firmware no longer publishes keeps its place,
shown in red, until the variable returns or is cleared from the Variable List.

The Viewer2000 `project_name` reported by HELLO is Scope2000's project identity.
Each named project has an independent workspace containing its Variable
Controller rows and history, Wave Layout and Dataframes, acquisition settings,
and panel geometry. Global
connection settings, verified CCS `.project` bindings, and per-project
workspaces live under the platform Scope2000 configuration directory. A
`build_hash` change re-enumerates the firmware catalog but never changes the
active project workspace when `project_name` is unchanged.

`project_name` is a workspace lineage key, not proof of source provenance.
Scope2000 cannot infer whether a copied directory is another checkout of the
same project or a new fork. A matching local baker report makes build
differences visible, but intentionally does not reset or block a same-name
workspace because ordinary firmware iteration also changes `build_hash`.

The File menu keeps an MRU list of up to 100 project caches. The first 10 are
available directly from `Open Recent Project...`; `More Projects...` opens the
project manager for rebinding CCS indexes, removing bindings, or deleting a
complete Scope2000 project cache without modifying the CCS source directory.

Legacy hardware protocols, connection clients, and firmware file workflows do
not belong in this process. They must be translated by a separate bridge and
must not change Viewer2000 protocol semantics, native sample widths, polling
cadence, SCI behavior, future EtherCAT assumptions, or UI data-path
performance.

## Script Runner

The Script Runner window (menu bar `</> Script`) runs Python experiment
scripts against the connected device: write parameters, wait, snapshot the
Wave view, gate on capture statistics, save CSVs and a run log. Scope2000 does
not ship a Python runtime. Settings › Script Runner picks a Python 3.10+
installed on the machine and builds a private virtual environment from it;
scripts and their pip packages live only there.

Scripts reach the device exclusively through the `v2k_` API, which services
every call through the same code paths and project safety policy as manual
operation: parameter writes are staged and committed and return once the
device acknowledges the commit, and only parameter variables are writable.
ABORT ends the script process and applies the script-declared `v2k_on_abort`
writes in one parameter commit. [SCRIPTING.md](SCRIPTING.md) is the script API
specification; `scripts/` holds templates.

All application settings — connection, Voltage Protect, Script Runner — are
pages of one Settings window.

## Development

```bash
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run
```

Use `cargo run` for local GUI bring-up. The initial transport is SCI over the
LAUNCHXL-F28P65X XDS110 virtual COM port; later transports must preserve the
same service semantics.

`V2kSource` is split into service semantics, message codec, and byte transport.
The initial transport is SCI. `ScopeBlock` keeps native sample widths and block
metadata until the plot or CSV boundary. A generic local byte-stream endpoint
is reserved for a future out-of-process compatibility bridge.

## License

Licensed under either Apache License 2.0 or MIT, at your option. The application
icon is original artwork owned by the project author and distributed under the
same dual license.
