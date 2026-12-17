# Benchmark collision geometry

`PROBE_NEEDED`

The offline evidence verifies **0 of 3** required bridge controls and **0 km²** of static collision coverage in the downtown domain. Coverage outside the verified set is unknown. The archive payloads may contain the necessary geometry. An offline reader would need to identify the colliders and their placements, verify their transform to route coordinates, and account for every relevant spatial cell.

## Offline evidence

The lane graph from `levels.rpf` contains 63,808 nodes, 145,518 link records, and 72,757 resolved undirected edges. The existing route generator keeps lane positions as XYZ and smooths and offsets them in that frame. On `origin/main` at `6cf8666d6`, `script_flight.rs` reads route XYZ and sends the interpolated position directly to `SetCamCoord` and the streaming focus. Lane and route coordinates use the same world axes and units with +Z up. The identity mapping is established for lane XYZ. Collision-asset vertex decoding, quantization, placement transforms, and any cell origins remain unverified.

The existing Hermite route model was sampled every 25 ms from the end of the opening hold through the last pose. For each sample the audit projects camera XY onto land lane segments, omits the 3,938-node marine component identified by the route generator, and checks for lane Z at least 0.5 m and at most 12 m away on each side of the camera. The two counts per radius are samples with a lower lane and samples with both a lower and an upper lane.

| Route | Timed span | Samples | 3 m XY radius, lower / both | 6 m XY radius, lower / both | 12 m XY radius, lower / both |
|---|---:|---:|---:|---:|---:|
| `a2fa76930` | 174.25 s | 6,971 | 6,969 / 0 | 6,971 / 0 | 6,971 / 0 |
| `298df45b4` | 202.00 s | 8,081 | 7,851 / 0 | 8,078 / 0 | 8,081 / 0 |

Each lane match supplies an interpolated centerline height. It supplies no road width, deck underside, abutment, portal, collision layer, or camera clearance. The samples therefore establish zero on-route bridge controls from the graph and leave actual bridge coverage unknown.

The following are candidate positive controls for the probe. Their XY positions are intersections interior to both projected land-lane segments, with at least 3 m between their interpolated Z values. The sites were selected by proximity to `a2fa76930` and spaced at least 100 m apart. Validate the structure and hit geometry live before counting a control. The offsets put all three outside the 12 m baseline audit corridor.

| Control XY (m) | Lower lane Z (m) | Upper lane Z (m) | Nearest baseline time after hold (s) | XY offset (m) |
|---|---:|---:|---:|---:|
| (1433.165, 2659.647) | 2.055 | 10.062 | 94.425 | 49.038 |
| (1371.416, 2744.028) | 2.001 | 10.747 | 91.400 | 66.646 |
| (1377.275, 2504.388) | 5.784 | 13.730 | 95.750 | 105.739 |

The dump has `levels.rpf` (76,155,065,056 bytes), `navmeshes.rpf` (6,707,512,496 bytes), `data.rpf`, `packs.rpf`, three `*_bvh4` archives and ten loose map `.ttpf` files. The scan read up to 16 MiB per window at the start, middle and end of each resource. Seven candidate RPFs opened with the same archive magic as `audio.rpf`. Those RPF windows contained zero `RSC7`, `RSC8` or `RSC9` markers. The audio control produced 399 `RSC8` and 51 `ADAT` matches. The map containers shared a separate header, and the sample contained two isolated resource-marker matches with no validated structure. The bounded scan measures format signatures and leaves the unsampled payloads, collision placements and covered cells unknown.

The candidate route audit's downtown predicate is the union of two closed rectangles in route XY. It uses x ∈ [−1300, 520], y ∈ [−900, 1200], and x ∈ [950, 2250], y ∈ [200, 2350]. That is 6.617 km². Treat that union as the coverage target used here and record its version with the probe. Its surface coverage has no verified cells. The route checker also needs coverage wherever either complete route runs outside these rectangles.

## Live probe design

1. Reuse the script tick and the flight's streaming focus. Bind read-only physics queries on the exact executable build after verifying the handler signature, argument and result layout, and static-world collision filter. Validate streaming readiness for the spatial cells intersected by each query. The existing collision request queues a load and the existing entity readiness check is local to that entity. A query needs evidence of readiness for its entire volume, including both levels of a crossing.
2. Hold at three separately verified stacked structures. Use a point between the expected layers and query up and down along the same XY column, then bracket the stack with queries from above the deck and below the lower surface. At each site record input XYZ, hit XYZ and normal, static category or collider identity, query completion, and the streaming evidence. Confirm two physical surfaces in the expected order, including a deck underside and a lower surface. Include an open-road floor control and a known intersecting volume to validate the overlap query and misses. If all three proposed sites cannot be verified as separate structures, retain them as candidates and report the missing controls.
3. Use the runtime Hermite path for both route commits, including the holds and all inter-waypoint intervals. Check center-column clearance up and down and query static overlap and swept volume throughout the corridor, including side walls and bridge portals. Freeze the required camera clearance envelope in the reviewed plan. Subdivide curves by a bound on their maximum deviation from a chord and inflate each swept volume by that bound so the chord checks contain the curve. Use a starting overlap test for each sweep. Thin obstacles or obstructed starts must produce a hit or an explicit unknown.
4. Tile the downtown union and track collision-data residency over the requested vertical band, with bounds, static layers, completeness, and overlaps at tile seams. To certify polygon-wide coverage, the source must enumerate the static collision cells and prove that every intersected cell is loaded and queryable for the requested layer and band, or supply an equivalent complete spatial snapshot. Keep the route-volume test ledger too. Successful point queries and route sweeps by themselves establish coverage only over the volumes they exercise. Any skipped or unproven polygon cell still blocks the polygon coverage claim.
5. Record the route commit and digest, title build identity, geometry query version, bounds and clearance envelope, attempted and completed volumes, nearest hits, and unknown or timed-out volumes. Keep the raw probe results local. The downstream verdict fails closed on unknown volume, failed controls, incomplete coverage, or intersection with the clearance envelope. Distinguish a completed miss in a verified loaded volume from a timeout, missing cell, or unsupported query.

The coordinator must add separate implementation and live-probe nodes and send the updated plan for review before starting the route checker. D1 authorizes the `pengvin run` / `pengvin benchmark` entry points for the separate approved live work. This research used read-only offline inspection and route calculations.

## Candidate bindings in build 1.0.2.1

The read-only executable has PE timestamp `0x6af783d4`, image size
`0x0b06d000`, and CodeView key `2A6912BAEB4F427F4C4C44205044422E1`.
All addresses below are RVAs. The script context reads the argument base
at context +0 and the return base at +8. The handlers load their native IDs
on the context's negative argument-count path. Each candidate ID must
match exactly one handler at its expected RVA, using both the ID reference
in `.text` and the function range in `.pdata`. Candidate execution also
requires the matching build identifiers and BLAKE3 fingerprint of the
handler, query, result, filter and focus-writer ranges in the instrument.
The PE relocation table has no entries in those ranges.

| Candidate | Handler and native ID | Statically observed call and layout |
|---|---|---|
| Ray | `+44631e0`, `c22b06f181160a27` | `+4463238` calls `+56c3330`. It reads packed four-float endpoints at argument offsets 0 and 0x10, a mask at 0x20, a 16-byte optional entity token at 0x28 and options at 0x38. The core passes the endpoints to `+51ae4b0` and queues a request via `+4a9130`. The wrapper sign-extends the returned 32-bit handle into one return cell. |
| Sweep and overlap candidate | `+4463270`, `f608cdcf55a4837c` | `+44632d1` calls `+447d2d0`. It reads the same endpoint layout, a float at 0x20, a mask at 0x28, a 16-byte token at 0x30 and options at 0x40. `+447d4f3` broadcasts the float and `+53159b0` writes the two endpoints and the broadcast value into the shape descriptor at +0x30/+0x40/+0x50. Submission uses `+4a9130` and the wrapper returns a 32-bit handle. The overlap diagnostic supplies equal endpoints to this candidate. |
| Result with material | `+445f320`, `cb8bc0376085add5` | `+445f35a` calls `+4483120` with a 32-bit handle and five output pointers. In order they point to a 32-bit flag, two 16-byte aligned vectors, a 32-bit material field and a 16-byte entity token. The result core calls `+1aba2a0`, which returns 0 for an invalid handle or state, 1 for pending and 2 after copying a completed record. `+44831b2` writes the flag after the collider registry check. `+44831bf` and `+44831c9` copy the vectors. `+44831e9` uses `+2a6520`, which writes four 32-bit words to the token. `+4483222` writes the material field. Some outputs are only written on the registry-success path. |

`+56c3510` maps candidate mask bit 0 to internal bit 2 and separately
expands other bits. Both selected query cores call that mapper and apply
the option decoder at `+56c3500`. The static read establishes the mapping,
with the category corresponding to bit 0 still unverified. The instrument
defaults to mask 1 and supplies options 0 and a zero optional entity token. A completed
record with an absent or false raw flag can also arise from the result
wrapper's collider registry check. A zero flag therefore carries no
certified miss evidence.

`+275ff60` writes focus mode 2 to `+ab56f20` and XYZ to `+ab56f30`.
The existing entity readiness handler at `+3c0ce60` calls `+2084750`,
which resolves one entity and reads its position at `+208477a`. The
callee at `+5254e00` constructs an AABB around that point. The sampled
focus and entity predicate supply no enumeration of the cells required
by any planned volume. Collision readiness remains unknown for every
volume.

## Probe manifests and local ledgers

`dev.script.geometry_probe` takes the path to a local JSON manifest.
Its required keys are `schema_version`, `route_digest` using the
benchmark route identity, `settle_ms` in milliseconds and `volumes` in
flight order. Each query supplies a unique integer `id`, a `kind`
(`ray`, `sweep` or `overlap`), `start_xyz`, `end_xyz`,
`radius_m` and `focus_xyz` in world metres. Rays have zero radius,
sweeps have positive radius, and overlap stations use positive radius
with coincident endpoints.

Version 2 manifests put route sweeps and overlaps in `volumes`, using
the route fields from the ledger contract below and adding `focus_xyz`.
Place control queries in `diagnostic_volumes` in flight order. They run
before route volumes and may specify `filter_mask` 1, 2 or 3. Mask 2
maps to `0x020000c0` and mask 3 includes those bits and internal bit 2.
Omitting the mask uses 1. Version 1 manifests treat every volume as
diagnostic.

Version 2 manifests may also supply `controls` and `tiles`. A control
has an integer `id`, a ledger control `kind`, an ordered list of
`probe_ids` referencing its diagnostic queries, and `expected_hits`
with `xyz` and unit `normal_xyz`. Supply two IDs for a stack, floor
then overhead, and one for each other control. Supply no expected hits
for miss or unloaded controls. A tile request has `id`, `min_xy`,
`max_xy`, and `z_band_m`. These inputs describe what the run must
prove. The current producer records control observations as unknown
and tile requests as incomplete until the evidence below is established.

The title process creates private files alongside the manifest, with
`.jsonl` for the qualified ledger and `.diagnostics.jsonl` for the
version 1 diagnostics. Each attempt needs unused paths for both files.
The diagnostics begin with one `header` line carrying
`schema_version`, `geometry_query_version`, `area_id`, `title_build_id`,
`route_digest`, `configured_route_digest`, `plan_digest` (BLAKE3 over
the exact manifest bytes), `candidate_requested`, `volume_count` and
`settle_ms`. The configured route digest comes from a read of the
configured route at hook setup and can be null. It identifies that read.
The diagnostic volume count includes controls and route queries. Each
`volume` line contains its full input, `outcome:
"unknown"`, `reason: "unverified_binding"`, `readiness: "unknown"`,
and `hit: null`. These lines are written before candidate binding and
also when there is no configured flight. Optional `control_probes`
records map `control_id` to its ordered `probe_ids`.

Candidate calls require the separate, default-off
`dev.script.geometry_probe_verify_candidates` setting and an installed
flight whose configured route digest matches the manifest. Each query
starts on a flight tick after focus stays within 0.25 m per axis of the
planned focus for the configured interval. Poll at most once per title
frame. A candidate still pending after two seconds ends candidate
collection for that ledger. Its current and remaining volume lines
retain their original outcome.

Each optional `candidate_observation` line names `volume_id` and adds
`state` (`completed`, `timeout` or `invalid`), the raw `handle`,
`frame_submitted`, `frame_polled`, `pending_polls`, `observed_focus_xyz`, `filter_mask`,
`options` and `raw`. The raw object contains the status, raw hit flag,
XYZ, normal XYZ, material and collider token. The hit flag, vectors,
material and token can be null. The handle joins the observations with
these additional traces:

- `raw.pre_registry` captures the completion helper at the call from
  `+4483164`. Its status maps 1 to request state 3 and 2 to request state 4.
  State 4 copies all 64 bytes before releasing the request. The trace
  records the copy as 16 little-endian words, with XYZ at word 0,
  normal XYZ at word 4 and the raw collider reference at word 8. The
  registry snapshot records generation match and object presence before
  the wrapper's gate. If generation and object resolve, it records the
  vtable and method RVAs, the category input word at object `+0x98`
  read by `+540d230`, and the entity-link inputs read by `+50bb7f0`.
  The category input remains raw until its filter and layer are verified.
- `raw.dispatch` captures the descriptor reaching `+0d0610` and the
  matched shape reaching the executor selector at `+5258cd0`. It
  correlates them by the result link at shape `+0x10`, written just
  before scheduling at `+4a9211`. The async descriptor copy retains
  this link in the shape block. It records both endpoint vectors,
  shape type, effective internal mask and the executor jump-table stub.
  The sphere sweep constructor sets type 6, which selects the handler
  at `+411110`. That handler constructs and normalizes a path from the
  endpoint difference. Coincident endpoints alone cannot verify a
  separate overlap operation.
- `spatial_at_submit` and `raw.spatial_at_poll` are bounded snapshots
  of the directory read by the entity readiness traversal through
  `+5254e50`. Each contains the radius-expanded query bounds, directory
  mask and count, and intersecting entries from the candidate ID list
  at context `+0x90`. The ID and bounds decoding follow `+52557a0`.
  The snapshot records the raw state word tested at `+52556c5`, along
  with how many entries could not supply candidate bounds. A missing
  snapshot has unknown state. A snapshot has no authoritative
  residency epoch and it cannot establish complete enumeration.

Every observation carries
`outcome: "unknown"`, `reason: "unverified_binding"` and
`readiness: "unknown"`. A consumer uses the volume lines for qualification
and can read observations to diagnose the candidate calls. Only a
verified implementation can produce `completed` (with a hit),
`miss`, or `timeout` as volume outcomes. Probe records stay local.

## Live checks required for promotion

- For the ray and result pair, record the handle transitions and confirm
  the output vectors against the open-road floor and the opposing
  surfaces at each of the three stacked-structure controls. Observe
  upward and downward hits, facing normals, expected XYZ, and a
  result identity trace back to static collision. Trace the underlying
  completed query on both a deliberately empty loaded volume and a known
  static hit whose collider lacks a registered entity, if present, to
  determine whether the candidate result wrapper drops geometry.
- For the sweep, use the same path through a known static obstacle at
  different radii so that only the larger swept volume intersects.
  Exercise a clear start and an obstructed start. At the overlap
  control, verify that coincident endpoints exercise a real overlap
  with positive and empty controls. If the engine treats that input as a
  degenerate sweep, establish a separate overlap binding.
- For the filter, trace internal mask bit 2 through the eligible collision
  categories. Show that it includes the required static surfaces and
  excludes a known dynamic obstacle in the same loaded area. For
  readiness, collect the IDs, residency and queryability of every static
  collision cell intersecting each tested volume, including both levels,
  edges and vertical bounds. Include a deliberately unloaded control
  whose absent residency prevents a miss verdict.
- Run the unloaded control first with focus and player far from one
  stacked site. Query the same lower-floor ray used on arrival, with
  the same bounds and mask and a distinct probe ID. On arrival, repeat
  the ray after the focus settles and capture the paired upper underside.
  Require the directory's raw states for the same cell IDs to change
  from demonstrably unloaded to queryable alongside the appearance of
  the known hits. Map every returned collider to a cell in that directory
  and verify that the directory accounts for every static cell in the
  query band. A disappeared ID, a timeout and an empty hit array each
  leave readiness unknown on their own.
- At the same loaded station, put an independently identified dynamic
  obstacle across a query that clears nearby static surfaces. Repeat the
  exact query with masks 1 and 2, using separate probe IDs. Require a
  positive dynamic hit under a comparison mask, the expected worker mask
  on both calls and evidence that bit 2 excludes the dynamic category.
  Confirm that bit 2 includes the static hit on the nearby floor or
  obstacle. Registry generation, a null token and material alone do
  not establish this category.

## Qualified local probe ledger, version 2

The offline checker accepts version 2 JSON Lines. Version 1 and
unpromoted bindings yield incomplete coverage. This is a private evidence
format. Its producer is responsible for making the observations and
promotion on the title build named in the header.

The first line has `event: "header"`, `schema_version: 2`, a positive
integer `geometry_query_version`, `binding_state` (`promoted` or
`unverified_binding`), `title_build_id`, `area_id: "dense-city-v1"`,
`route_digest`, `configured_route_digest`, and `volume_count`. Both
digests use the benchmark identity of the exact route bytes. The
configured digest can be null when the route could not be read. The
volume count includes every attempted route volume and must match the
number of volume records. Only a verified binding can declare promotion.
The producer establishes promotion through the live checks above on the
exact build, including the static filter and cell readiness.

Every subsequent line is one of these records:

| Event | Required data |
| --- | --- |
| `control` | Unique integer `id`, `kind`, and `expected` and `observed` evidence objects |
| `tile` | Unique integer `id`, `min_xy`, `max_xy`, `z_band_m` as `[min_z,max_z]`, `layer`, and Boolean `complete` |
| `volume` | `volume` input, `outcome`, `readiness`, optional `reason`, `hit` (object or null), and `tile_ids` naming the certified tiles used for this query |

Coordinates, bounds, and radii are world metres. The qualified layer
identifier is `static_world`. A hit object has `xyz`, `normal_xyz`,
and `layer`. Normals are unit vectors. A completed route query with a
hit fails clearance. A miss can contribute only with verified
readiness, no failure reason, and no hit. A timeout, an unknown result
or readiness, or an `unverified_binding` reason fails closed. Candidate
observations remain in version 1 diagnostics.

Record each non-stack control kind once. Each control evidence object
has `outcome`, `readiness`, and `hits` in
the order described below. Hit controls use `completed` and
`verified`. Miss controls use `miss`, `verified`, and an empty hit
array. Each expected hit must agree with the observed static hit
within 0.5 m, with facing normals.

- Supply at least three `stack` controls at separate structures.
  Record the lower floor hit first, then the overhead underside hit,
  with opposite vertical facing and XY positions within 0.25 m of
  each other. Stack control sites must be more than 1 m apart in XY.
- Supply `open_road_floor` with one upward-facing hit.
- Supply `obstructed_overlap` with one hit and `empty_overlap` with a
  miss. Supply `radius_sweep_hit` with one hit and `radius_sweep_miss`
  with a miss on the same path at a smaller positive radius. Both
  radius sweep records require a `query` object with `start_xyz`,
  `end_xyz`, and `radius_m`. Supply `obstructed_sweep_start` with one hit.
- Supply an `unloaded` control with an empty hit array and the
  `unloaded` outcome and readiness in both evidence objects. This is a
  positive observation of absent cell residency on the control.
  An unloaded route volume cannot qualify.

A tile can claim `complete: true` only with residency and queryability
verified over its full XY rectangle, vertical band, and layer at the
recorded queries. For each query the named complete tiles must cover
its radius-expanded axis-aligned bounding box, including all tile seams
and the entire vertical band of the box. Tiles can overlap. A passing
route proves coverage of its own corridor.

Each volume input has a unique integer `id`, `kind` (`sweep` or
`overlap`), `start_xyz`, `end_xyz`, and `radius_m` as used by the
query. A sweep has distinct endpoints and references an earlier
`overlap` volume by `start_overlap_id`. That overlap uses the sweep
start as both endpoints and a radius at least as large as the sweep.
An overlap uses coincident endpoints and omits `start_overlap_id`.
A volume that certifies a route interval has
`segment: { "leg": 0, "from_u": 0.0, "to_u": 1.0 }`. A sweep always
certifies an interval. An overlap can certify an interval whose curve
and clearance envelope fit in its stationary volume, or omit
`segment` to serve as a sweep's starting-overlap test.

Segment fields use the zero-based runtime Hermite leg index and the
normalized leg parameter. Intervals for each leg must appear in flight
order and partition [0, 1], with adjacent endpoints equal and no
overlap. The first volume's curve envelope includes the opening hold,
whose camera position is the start of the first leg. The last curve
envelope includes the final pose. The checker uses the restricted
Hermite curve's Bézier control hull to bound its distance to the
queried chord, with a roundoff margin for the runtime's f32 position
arithmetic. Each query radius must cover that bound plus 3 m.
Subdivide the curve and inflate each sweep radius accordingly. A clear
ledger certifies a lower bound of 3 m throughout the route.

The offline motion report samples runtime camera positions and
velocities at every leg join and at steps of at most 25 ms within each
leg. Distance is the sum of horizontal chords, clipped against each
city rectangle for the city total. Speed comes from the runtime XY
velocity, including the two cruise boundaries. Velocity differences
estimate lateral acceleration, and differences between adjacent
interval midpoints estimate lateral jerk and yaw acceleration, including
across joins. Heading differences unwrap across the ±180° seam.
