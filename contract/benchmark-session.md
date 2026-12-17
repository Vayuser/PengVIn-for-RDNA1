# Benchmark session and export acknowledgement

The host prepares a session for an explicit `pengvin benchmark` or on
the first benchmark request during play. The default local state is
`$XDG_STATE_HOME/PengVIn/benchmark-session.json`. A configured
`dev.script.benchmark_session` overrides that location. The host gives the
title process the resolved path through that setting. XDG defaults follow
PengVIn's path helpers.

## Route certificate

`pengvin benchmark certify RUN_ID` reads the saved export in the canonical
benchmark directory and compares its build with the configured title's PE
identity. Pass `--game DIR` before `certify` to select the title explicitly.
Certification requires the embedded route hash, all six ordered segment
boundaries, a completed run with a loss-free terminal flush, zero observed
card faults, and no camera retake or route abort.

The command atomically installs `benchmark-route.json` in
`$XDG_DATA_HOME/PengVIn` with these keys.

| Key | Value |
| --- | --- |
| `schema_version` | Integer `2`. |
| `route_hash` | 64 lowercase hex digits from the loader's domain-separated runtime route hash. |
| `title_build_id` | Loaded PE identity, `pe-<8 hex timestamp>-<8 hex image size>-<CodeView symbol key>`. Use `no-codeview` for the final component when absent. |
| `offline_report_digest` | Lowercase BLAKE3 hex of the exact committed `benchmark-route-report.json` bytes. |
| `live_flight` | Object with `run_id` and `export_digest`, the lowercase BLAKE3 hex of the exact saved export bytes. |
| `clearance` | `"not_proven"` |
| `clipping_timing_impact` | `"unproven"` |

The host reads the certificate when arming the title session and compares
its route and report digests with the embedded inputs. The collector also
requires the title process to report the certified PE identity during the
live session. A complete embedded flight can run and export with verdict
`no` and reason `uncertified` before certification. Use that export to
certify and start a fresh title session to use the certificate.

## Local session file

The host atomically replaces the whole JSON object. It includes
`session_id`, `certified_route_hash`, `certified_build_id`, `route_path`
and `runs`. An empty `route_path` selects the embedded flight. CLI
`--route FILE` supplies the path for a diagnostic autostart. The benchmark
menu starts the embedded flight. Certificate fields contain empty strings
before certification. The local object also includes `system` and
`settings` using the export's sanitized provenance and launch snapshot.
The session file contains local paths and is for local use.

Run IDs take the form `<session_id>-<positive decimal index>`, starting
at one. A `session_id` is 32 lowercase hexadecimal digits. Each element
of `runs` has the following fields.

| Key | Value |
| --- | --- |
| `run_id` | ID of the matching flight and export. |
| `state` | `saving` after the run opens, then `saved` or `failed`. |
| `path` | Local export path for `saved`, otherwise null. |
| `provisional_verdict` | Null while evidence is pending, then the evaluated verdict before writing. |
| `final_verdict` | Null during `saving`, the exported verdict for `saved`, or `no` with `export_failed` for `failed`. |
| `summary` | Export statistics when available, otherwise null. |

## Results presentation

The host passes a presentation policy with the title handoff. A benchmark
the title starts itself (F11 or the pause menu) always shows the
full-screen results and waits for Back to game, Run again or Exit title.
A benchmark the host starts from `pengvin benchmark` is silent by default:
it saves the export, logs the terminal summary and ends the title without
a screen. `pengvin benchmark --results` shows the full-screen results and
ends the title after 60 s without input. The screen covers the whole
output; it is not a panel over the scene.

## Publication order

Evidence and transport loss are tracked per run ID. Resource checks use
the measured interval. Card faults use the active run's monotonic bounds.
The child closes GPU timing at `MeasureClosed`, drains the samples at the
bounded deadline or `FlightFinished`, then sends a terminal flush. The
host writes the schema-4 JSON report atomically at
`$XDG_DATA_HOME/PengVIn/benchmarks/<run-id>.json`, publishes the terminal
session state, emits the benchmark `ended` event with the run ID and
nullable path, then acknowledges the run with `saved` only when both the
export and the local session file were written, and `failed` otherwise.
The child waits up to 30 seconds for the acknowledgement before the
results screen can close or the title ends. If confirmation is unavailable,
the results screen shows “Save not confirmed”. A failed export or session write publishes
`failed` with a null path before the acknowledgement. On `failed` or a
broken channel the title ends and the `pengvin` process exits non-zero;
the title process's own status is not the signal. The menu can use the
local run entry to display the result.

If the title crashes or is cancelled before a terminal flush, the host
finalizes the active attempt once after the child channel closes. If no
attempt opened, an explicit benchmark gets one synthetic attempt. Both
paths record an incomplete flush and a `no` verdict. Interactive
play without an active benchmark creates no report on exit.
