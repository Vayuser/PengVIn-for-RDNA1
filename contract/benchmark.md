# Benchmark evidence contract, version 3

`pengvin benchmark` runs the embedded camera flight and writes one shareable
JSON report. The CLI, launcher and in-game menu use the same embedded
`config/flight-stress.txt` route and verdict. An explicit `--route FILE`
selects a diagnostic flight ineligible for a passing verdict.
Benchmark frame rates measure the host's acceptance of the title's base frames.
No flight generates frames. `pengvin benchmark` launches with
`display.frame_generation` off, whatever the config and `--set` say. In a
session that generates frames, PengVIn's own swapchain replaces AMD's before
the first sampled present attempt and AMD's returns after sampling stops.

## Run identity and clock

The launcher assigns a new opaque, unique `run_id` for every attempt. The child
and the collector use the same ID. The ID carries no host or account identity.

The route identity is lowercase BLAKE3 hex over the UTF-8 bytes
`pengvin-benchmark-route-v1`, one NUL byte, the UTF-8 dense-city area ID, one
NUL byte, and the exact route-file bytes in that order. Comments, whitespace,
and line endings are part of the route identity. Compare the identity computed
from the bytes actually parsed by the child with the expected identity.
A change to the polygon definition requires a new area ID. The route
certificate binds the embedded route hash, title build, offline motion
report digest and one completed embedded flight. See the
[session contract](benchmark-session.md) for certificate installation.

Each `at_ns` is an integer timestamp from Linux `CLOCK_MONOTONIC` in
nanoseconds, relative to the same origin in every producer (the launcher's
monotonic timestamp before starting the child). Use this clock for all
segment boundaries and frame intervals.

A `present_id` is a run-local unsigned integer starting at 1. Assign it
once per base-frame present attempt on the title's active output path, in
submission order, and preserve the sequence across swapchain rebuilds.
Record `accepted` at the host WSI result `VK_SUCCESS` or `VK_SUBOPTIMAL_KHR`,
`rejected` for other unsuccessful attempts, and `no_surface` if an attempt
cannot reach WSI. Exclude generated, setup and splash presents. An attempt
ID is independent of the title's frame counters and Vulkan present-ID
extension values.

## Segments and events

The camera controller emits the start and end of `warmup`, `measured`, and
`cooldown` in that order. The route's measurement markers delimit the moving
warmup, measured flight, and moving cooldown. Segment intervals are half-open
`[start_ns, end_ns)`. Adjacent segments may share a boundary and each
completed segment has positive duration. Timing includes takeoff and landing.
Loading, teleports, and initial camera setup precede measurement.

Each event also carries a run-wide `seq`, starting at 1 and contiguous in a
complete report. Assign it before any lossy transport. Write events in
sequence order. Timestamps record when events occurred, independent of when
a receiver drained the buffer. Timestamp ties are allowed across sources.
Present timestamps must increase in present-ID order within the measured
segment.

| `event` | Other fields | Evidence |
| --- | --- | --- |
| `segment_started`, `segment_ended` | `segment` | Runtime phase boundary |
| `present` | `present_id`, `outcome`, `work`, `timing` | Base-frame host present attempt and sampled work and timing |
| `hud_run` | `levels`, `sampler` | Measured-window level changes and sampled HUD work spans |
| `focus_run` | `losses` | Observed window focus losses clipped to the measured window |
| `resources` | `ram_bytes`, `vram_bytes` | Sampled resident title-process memory and actual per-process device-local memory usage where available |
| `camera_retaken`, `route_aborted` | None | Runtime intervention or aborted route |
| `run_ended` | `outcome` | `completed`, `interrupted`, `title_failed`, or `device_lost` |
| `flush` | `outcome`, `lost_events` | Terminal `complete` or `incomplete` and the total lost event count |

A complete flush comes last, after all producers have stopped and the
collector has drained the stream through `run_ended`. Count all known
transport drops, even if they leave no sequence gap. Missing terminal
evidence, gaps, duplicated sequence numbers or present IDs, or a nonzero loss
count prevent an eligible result. Preserve gaps in the captured sequence.

The camera flight and present sampling continue when the title window loses
focus. Startup auto-accept still requires focus. During the flight each
observed loss lasts until focus returns or the flight ends. The optional
`focus_run` event contains `{start_ns, end_ns}` intervals. Intersect each
interval with the half-open measured window and omit empty intersections.
An overlap disqualifies the run, which still opens its results and saves
its export. Earlier schema-4 reports without the event remain readable.

`work` carries `draws`, `urgent_compiles`, `urgent_links`, and `hold_ns`, or
is null when the sample is unavailable. Attribute work to the next present
attempt into which the sampler folded it, including accepted presents used
for frame timing. Choose the segment using that attempt's timestamp and the
half-open bounds. The individual shader operation times are unavailable.

### Present timing

The loader supplies the fresh run ID and its epoch to the sampler. Each
successful start retains that epoch in samples and resets present IDs.
Queued presents and timestamp observations carry a unique process-local
generation, so two runs may use the same loader epoch. Callbacks from a
retired generation contribute only to the separate process-wide stale count.

The collector adapts the loader callbacks to these entry points in
`pengvin_gpu::frame`.

| Signature | Call site |
| --- | --- |
| `start_present_sampling(run_id: &str, epoch: u64, origin_ns: u64, next_seq: fn() -> u64) -> bool` | Loader start callback before warmup. The collector supplies the absolute clock origin and its shared, nonblocking sequence allocator. |
| `drain_present_samples(run_id: &str) -> Option<PresentSamples>` | Collector polling during sampling and closing. The batch includes available samples and incremental event loss. |
| `begin_present_drain(run_id: &str) -> bool` | `MeasureClosed` at entry to cooldown. Repeated calls leave the first closing deadline in effect. |
| `try_stop_present_sampling(run_id: &str, flight_finished: bool) -> Option<PresentSamples>` | Poll with `false` after closing starts. At `FlightFinished`, call with `true` for any remaining terminal batch. |
| `stop_present_sampling(run_id: &str) -> Option<PresentSamples>` | Immediate terminal batch on an error path, including startup timeout. |
| `current_present_attempt_id() -> Option<u64>` | Pass to the loader's diagnostic present-ID reader. The atomic value includes in-flight and unsuccessful attempts. `latest_present_id()` returns the same value. |

The lifecycle methods that receive a run ID only act on the matching run.
A terminal batch retires that run, so a subsequent stop returns `None`.
`current_present_attempt_id` returns `None` before the first attempt and after
retirement.

A title frame's CPU interval is the wall-clock time on the presenting
thread from its previous nonempty PresentX return to this PresentX call.
`cpu_busy_ns` is null until that thread has a preceding return in this epoch.
It includes scheduling delays and time spent in other calls. The unit
is wall-clock nanoseconds on the presenting thread.

The title GPU interval is attributed by submission order. A nonempty
PresentX call seals the title batches registered for Vulkan submission
since the preceding call, across all D3D12X queues. The host WSI timestamp
still determines which benchmark segment receives the sample. The first
call has a partial GPU submission window. Each command-bearing
ExecuteCommandLists batch gets a top-of-pipe and bottom-of-pipe timestamp
around its command buffers. A staged copy in the same batch is included.
Separate runtime prologue, signal-only, transfer helper, and present
composition batches are outside these title intervals. The bracket can
include pipeline stalls and does not measure individual engine occupancy.

`gpu_busy_ns` is the union length of the title batch intervals across
queues. `gpu_span_ns` runs from the earliest start to the latest end. Both
require every title batch in the frame and a verified common Vulkan
Device timestamp domain. The runtime checks for that domain and enables
`VK_KHR_calibrated_timestamps` or `VK_EXT_calibrated_timestamps` to guarantee
cross-submission comparability. It unwraps valid timestamp bits only when
the elapsed host time bounds the possible wrap. It leaves both fields null
for a partial window, missing query or ambiguous clock. The corresponding
`gpu_status` values are `incomplete_window`, `missing_query`, and
`no_common_domain`. A usable result has status `measured`.
`title_queries_lost` counts unavailable or expired title batch queries.

`gfx_busy_ns` applies the same union to the title's graphics queue only.
It can survive a missing query on another queue. Without a verified
common domain, a single graphics submission still provides this value.
`composition_gpu_span_ns` brackets the separate base-frame swapchain
composition command buffer, including the HUD and any transfer it records.
`composition_query_lost` records a failed or expired composition query on
a supported queue. Optional duration fields are null when unavailable.

Query reads are nonblocking. Marker slots are reused after the existing
lane timeline or present fence has passed and previous readers have
released the query. A query still missing after eight later present
attempts is lost. Closing stops admission of new samples and allows
pending samples to resolve. The collector can take the terminal batch
as soon as those samples resolve. `FlightFinished`, eight later PresentX
calls, or 500 ms after `MeasureClosed` ends the drain, whichever comes
first. A poll at that point includes completed query results and marks
the remaining queries lost. Missing timing queries do not drop the
present event or change benchmark eligibility.

The instrumentation adds two marker command buffers and timestamp writes
per sampled title batch, two writes to the sampled composition command
buffer, bounded query storage, and nonblocking host reads of query values
and existing lane timelines. It reuses the existing GPU submissions and
completion signals. Query reads never request a wait.

The collector records `checks` with `instruments_off`, a count of the run's
`card_faults`, and the peak measured-segment `peak_psi_some_avg10`,
`peak_vram_percent`, and `peak_gtt` from the machine and card probes.
`display_changed` is true when, at the run's start, the window mode, frame
pacing or VSync the PengVIn page applied differs from what the title booted
with: the launch snapshot and display provenance then describe the boot
values, not necessarily the run's. A pick or reset back to the boot value
(a saved 16.667 ms is the 60 FPS row), or "title timing" on a capped boot, is
no change; output size and upscaler picks only apply on the next launch.
`instruments_off` covers the benchmark's perturbing debug instruments,
including crumbs and kernel ioctl probes. `peak_gtt` is null for missing
measurement, `{"status":"not_applicable"}` when the selected card has no GTT
budget to measure, or `{"status":"measured","percent":…}` for a usable
sample. The percentages refer to card-wide usage relative to the card's
VRAM and GTT limits. When a driver exposes no card-wide VRAM counter
(proprietary NVIDIA), `peak_vram_percent` is instead this process's use of
the driver's device-local memory budget, and GTT is reported as not
applicable. Per-process byte samples remain in resource events.

## Verdict and statistics

The verdict object has `status: "yes"` when the required evidence is complete
and the run meets all conditions. Otherwise the verdict is `"no"`. Include
all applicable reason codes once in the order below, including missing
evidence. Readers treat `"not_shown"` in older reports as `"no"`.

| Reason code | Meaning |
| --- | --- |
| `interrupted` | A run was interrupted |
| `title_failed` | The title exited unsuccessfully |
| `device_lost` | The runtime reported loss of the device |
| `route_mismatch` | The observed route hash differs from the embedded route hash |
| `route_aborted` | The camera route stopped early |
| `camera_retaken` | The camera lost control during the benchmark |
| `present_rejected` | A measured attempt was rejected or had no surface |
| `settings_mismatch` | The effective configuration violates benchmark requirements, including enabled frame generation |
| `uncertified` | No current certificate matches the embedded route, motion report, and loaded title build |
| `route_unqualified` | The run used a manual route |
| `instruments_on` | Perturbing instruments were enabled |
| `card_fault` | At least one card fault, timeout or reset was observed |
| `urgent_compile` | An urgent compile was attributed to a measured present attempt |
| `memory_pressure` | Peak PSI some avg10 exceeded 5 |
| `vram_near_limit` | Peak VRAM usage exceeded 98% |
| `gtt_near_limit` | Peak GTT usage exceeded 90% |
| `hud_changed` | The HUD level changed in the measured window |
| `display_changed` | The display or pacing the PengVIn page applied differs from boot |
| `focus_lost` | The title window was unfocused during part of the measured window |
| `missing_run_end` | The terminal run outcome is unavailable |
| `missing_samples` | Fewer than two accepted measurements are available in the measured interval |
| `missing_provenance` | The observed route hash, required runtime identity, effective settings, or offline route qualification is unavailable |
| `invalid_segments` | Segment boundaries are missing, malformed, or out of order |
| `invalid_present_sequence` | Present IDs or measured timestamps fail the ordering contract |
| `event_loss` | The event stream is discontinuous or reports drops |
| `incomplete_flush` | The producer and collector did not confirm a complete drain |
| `missing_launch_snapshot` | The launch configuration snapshot for this run is unavailable |
| `missing_instruments` | The instrument state is unavailable |
| `missing_display_check` | Whether the display or pacing changed since boot is unavailable |
| `missing_card_faults` | The collector could not check for card faults |
| `missing_urgent_compiles` | Urgent compile evidence for measured attempts is unavailable or incomplete |
| `missing_memory_pressure` | No valid measured-segment PSI sample is available |
| `missing_vram` | No valid measured-segment VRAM percentage is available |
| `missing_gtt` | GTT applicability or a valid GTT percentage is unavailable |
| `missing_hud_timing` | A required HUD measurement is unavailable |

The byte samples for title-process RAM and VRAM are optional.
Required provenance consists of the
runtime and title build identities, dirty state where the build embeds a
source revision, CPU/GPU/driver and kernel identities, the effective render
and output sizes, upscaler, actual frame-generation setting, cache state,
and the fixed route's qualification. `cold` and `warm` describe the observed
shader-cache state. Use null when a property is unknown and preserve the
reason in the verdict where it applies.

Count intervals between adjacent accepted attempts with adjacent present IDs
whose timestamps both lie in the measured interval. Exclude boundary
intervals. Mean FPS is `interval_count * 1e9 / sum(interval_ns)`. The 1% and
0.1% lows use the reciprocal of the mean of the slowest
`ceil(interval_count * fraction)` intervals. P99 and P99.9 frame times are
nearest-rank quantiles of interval durations, and median frame time is the
middle value or midpoint of the two middle values. Require at least 100
intervals for 1% low and P99, and at least 1,000 for 0.1% low and P99.9.
Convert frame intervals to milliseconds in the report. Report the maximum
observed RAM and VRAM samples inside the measured segment separately, in
bytes. Missing resource values are null and are excluded from maxima.
Publish the top-level summary statistics for a `yes` verdict.
For `no` verdicts, top-level statistics describe valid measured intervals and include `diagnostic: true`. They are null when no valid measured intervals exist. These reports retain the evidence and diagnosis.

The diagnosis lists segment summaries and the run-wide
`reported_lost_events` from the flush, or null when no flush reported a
count. It includes the number of present attempts, the number with a work
sample, summed `observed_work` (null if no work samples are available),
and up to ten longest valid intervals in descending order. Each interval
identifies its ending present and timestamp with `present_id` and `at_ns`,
gives its duration as `interval_ns`, and carries that present's `work`.
Segment statistics and `stutter_count` are null when no valid intervals are
available. A stutter is an interval strictly above both twice the median
and the median plus 8 ms. The work totals and frame times describe captured
samples. A dropped sample does not provide a segment or timestamp.
Each segment also has a `timing` object over its accepted presents.
The five duration keys match the present timing fields. Each contains
`count`, `min`, `avg`, and `max` in nanoseconds (with `count` in samples)
or is null when no values are available. The average may be fractional.
`gpu_incomplete_windows`, `gpu_missing_queries`, and
`gpu_no_common_domain` count presents by status.
`title_queries_lost` and `composition_queries_lost` count lost queries.

## Shareable JSON

Encode integers as JSON numbers, times as integer nanoseconds, and use only
finite JSON numbers for derived statistics. Optional fields are explicitly
null when unavailable. The top-level object contains these fields.

| Key | Shape |
| --- | --- |
| `schema_version` | Integer `4`. Schema 3 reports remain readable. |
| `evidence` | Object with `run_id`, observed `route_hash` (null if unavailable), `clock: "monotonic"`, `provenance`, `launch_snapshot`, `checks`, `requirements`, and ordered `events` |
| `verdict` | Object with `status` and, on `no`, nonempty `reasons` |
| `statistics` | Object described below, or null |
| `diagnosis` | Object with `segments` and `reported_lost_events` |
| `lows_definition` | `worst_frame_time_mean_v1` |
| `hud` | `levels` timeline in the measured window and `overhead_included: true` |
| `timing` | `hud` timing summary for the measured window |

Every benchmark flight starts at F3 Ultra and restores the previous level
after the report. The timeline starts with the level active at the measured
window's opening timestamp, then lists each in-window change as
`{at_ns, level}`. Any change inside the window gives `no` with
`hud_changed`, including a change back to the opening level. Results
compare eligible runs at the same measured level.

The reported frame and composition times include HUD overhead. The
`timing.hud` object records `cpu_present_ns` for panel preparation and draw
recording, `cpu_sampler_ns` for off-thread gathering, painting and
encoding, and `gpu_compose_ns` for the overlay draw. GPU composition
timing brackets the HUD draw and excludes the scene and the final HDR
transfer. A measure has integer `total`, `p50` and `p99` fields in
nanoseconds. Percentiles use nearest rank over accepted presents in the
measured window. Sampler spans are clipped to that window and attributed
to the next accepted present, or the final accepted present when the
span ends after it. A known absence of overlay work contributes zero.
An unavailable measure is null and cannot satisfy `yes`.

`requirements` has the fixed `route_hash` and `qualification`.

| Qualification status | Meaning | Eligible for `yes` |
| --- | --- | --- |
| `offline_certified` | A matching certificate is installed. Carries `offline_report_digest`. | Yes, when the other verdict checks pass |
| `uncertified` | The embedded flight lacks a matching certificate. A complete export can be used to certify. | No |
| `manual` | CLI `--route` selected a diagnostic flight, including an identical copy of the embedded route. | No |
| `passed`, `failed`, `not_shown` | Legacy export statuses. | No |

`provenance` has
`pengvin_revision`, `pengvin_dirty`, `title_build_id`, `cpu`, `gpu`,
`driver`, `kernel_release`, `cache`, `shader_object_cache`, `render_extent_px`,
`output_extent_px`, `upscaler`, and `frame_generation`. Extents are arrays
`[width, height]` in pixels. Build and host identity fields and upscaler
are strings, and the dirty and frame-generation fields are booleans.
The extents and upscaler are the values the title reports after applying its
own patches, such as an FSR preset whose module did not load or a saved
aspect-ratio override; they fall back to the resolved settings when the title
reports none. `upscaler` is `fsr4:<quality>` or `fsr3:<quality>` when
FidelityFX runs, `title` when the title's own upscaler runs, and `off` when
none does. Exports from before `display.upscaler` carry the FSR 4 preset
alone, or `off` for the title's own upscaler.

`shader_object_cache` identifies the shader-object store by its versioned key
and reports `listed`, the distinct object keys on its capped preload list.
A CLI launch observes the list when the title opens its store. An in-game
benchmark or repeat observes the same store's list as the benchmark starts.
`cache` is `"cold"` when `listed` is zero and `"warm"` otherwise. Both fields
are null when no store was observed. Older exports with only `cache`
describe the driver cache.

The statistics fields are `interval_count`, `mean_fps`, `low_1_percent_fps`,
`low_0_1_percent_fps`, `median_frame_ms`, `p99_frame_ms`, `p999_frame_ms`,
`max_frame_ms`, `sampled_peak_ram_bytes`, and `sampled_peak_vram_bytes`.

The launcher captures `launch_snapshot` once for `run_id`, after resolving
settings and child environment overrides and before starting the child.
The export uses that stored snapshot. The value is null when the snapshot
is unavailable. The payload fields beside `run_id` are
`env`, `dropped_env`, `settings`, `dropped_settings`, and `conditions`.
The fixed conditions are `clock: "12:00:00"`, `weather: "sunny"`,
`max_wanted_level: 0`, and `invincible: true`. Counts cover
entries omitted by the exact-key and value rules.

Environment values are JSON booleans from `0` or `1` for `DISABLE_LSFGVK`,
`DISABLE_MANGOHUD`, `MANGOHUD`, `MESA_SHADER_CACHE_DISABLE`,
`RADV_UM_STATS`, `SDL_JOYSTICK_DISABLE_UDEV`, `__GL_SHADER_DISK_CACHE`
and `__GL_SHADER_DISK_CACHE_SKIP_CLEANUP`. The two NVIDIA size keys
`__GL_SHADER_DISK_CACHE_MAX_SIZE` and `__GL_SHADER_DISK_CACHE_SIZE` are
unsigned integers. `MESA_SHADER_CACHE_MAX_SIZE` converts a K, M or G size
to bytes and uses GiB for unsuffixed numbers. RADV flags are arrays parsed
from comma-separated allowlisted tokens. `RADV_DEBUG` admits `nocache`,
`noibchaining` and `nodcc`. `RADV_EXPERIMENTAL` admits `transfer_queue`.
`RADV_PERFTEST` admits `localbos`, `nosam` and `sam`. An unsupported value
drops the whole entry.

Settings entries carry `value` and `origin` with category
`default`, `file`, `menu`, `profile`, or `flag`; `menu` appears only in
exports from before the pause menu's settings moved into config.toml. The admitted settings
keys and their value types are listed below.

| Value type | Exact settings keys |
| --- | --- |
| Path presence (`set` or `unset`) | `game`, `paths.saves`, `paths.cache`, `paths.logs`, `paths.deps`, `title.dialog`, `display.hud_config`, `input.mouse_tune`, `dev.threads_log`, `dev.mod_menu`, `dev.script.route` |
| Boolean | `title.splash`, `title.menu`, `display.fullscreen`, `display.vsync`, `display.frame_generation`, `display.hud`, `display.hdr`, `audio.mute`, `run.rest`, `profiling.ops`, `dev.arena`, `dev.hold_watchdog`, `dev.dump_shared` |
| Number or optional number | `profiling.sample_hz`, `profiling.deep_every`, `profiling.deep_slow_ms`, `profiling.bare_every`, `display.hdr_peak`, `display.hdr_paper_white`, `display.render_scale`, `display.hdr_ui_white`, `display.perf_hud_scale`, `display.perf_hud_alpha`, `display.perf_hud_background`, `dev.present_limit` |
| Enum or a checked variant | `display.frame_interval`, `display.frame_start`, `display.output`, `display.upscaler`, `display.upscaler_quality`, `display.perf_hud`, `display.perf_hud_corner`, `driver.vulkan`, `run.precompile`, `title.console`, `audio.speakers` |

`display.upscaler` admits `title`, `fsr4`, `fsr3` and `off`;
`display.frame_start` admits `off`, `present_timed` and `anti_lag`;
`audio.speakers` admits `auto`, `stereo`, `5.1` and `7.1`;
`display.upscaler_quality` admits `native`, `ultra_quality`, `quality`,
`balanced`, `performance` and `ultra_performance`. Snapshots from before
`display.upscaler` carry `display.fsr4` with `off` or one of those qualities
and stay valid, and snapshots from before `display.frame_start` carry
`dev.anti_lag` with a boolean and stay valid.

A custom `driver.vulkan` manifest carries the allowlisted driver family
and only the presence of its ICD path. Use an allowlist for provenance.
Keep usernames, hostnames, raw device identifiers,
serials, path text, command lines, unfiltered environment, raw logs, title
files, and saves out of the export. A host fact that named the user, the
host, or one dot-separated label of the host name carries `[withheld]` where
the name was. Finalize the export atomically. The
optional CLI JSON event mode writes one evidence event per line and can emit
a final verdict after the flush. The report remains the versioned exchange
format.

## Offline route qualification

`pengvin benchmark check-route --json` emits the deterministic embedded
route report using the flight parser and pose interpolator. Its exit status
reports whether all seven motion thresholds pass. The emitted bytes are
committed as `contract/benchmark-route-report.json`. Clearance and the
timing impact of clipping remain unproven for the route certificate.

`pengvin benchmark check-route ROUTE [--geometry FILE]` checks an authored
route, with a successful exit requiring both motion and verified clearance.

Check one continuous parsed flight area with a player start. Warmup is outside
the offline motion measurements. Use the horizontal arc length of the
runtime camera pose and speed from its horizontal velocity, in world metres
and seconds. Thresholds apply through the measured flight.

| Quantity | Requirement |
| --- | --- |
| Horizontal distance | 6,000–8,000 m, inclusive |
| Mean speed | At least 32 m/s, across the full measured flight |
| Minimum speed | At least 18 m/s outside the first and last 8 s |
| Distance inside the dense-city area | Strictly greater than two thirds of the horizontal distance |
| Absolute lateral acceleration | At most 10 m/s² |
| Absolute lateral jerk | At most 50 m/s³ |
| Absolute yaw acceleration | At most 20 degrees/s² on continuously unwrapped camera yaw |

Lateral acceleration is the signed component of horizontal acceleration
perpendicular to travel. Lateral jerk is the rate of change of that
component. Evaluate with the actual interpolator, including leg joins.
Report the method and resolution used for derivative bounds. A clearance
claim requires at least 3 m from surfaces throughout the route and
whole-route coverage by qualified geometry, including
stacked surfaces and the space between stations. See the separate
[geometry contract](benchmark-geometry.md) for the source and coverage
requirements. Missing or partial coverage yields `not_shown` clearance
and a non-passing route check.

The dense-city area ID is `dense-city-v1`. Its two closed polygons are
defined in title world XY metres by these vertices. Connect the last
vertex back to the first.

| Polygon | Vertices |
| --- | --- |
| Downtown | (−1300, −900), (520, −900), (520, 1200), (−1300, 1200) |
| Beach and retail district | (950, 200), (2250, 200), (2250, 2350), (950, 2350) |

Both polygons have the same weight. Count distance along the curve inside
their union, with boundaries included, and use the underlying horizontal
distance for the denominator.
