use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::Deserialize;

use super::{
    Area, ClearanceReason, ClearanceReport, DENSE_CITY_AREA, Error, MIN_CLEARANCE_M, pose,
};
use crate::route::flight::Waypoint;

type Point = [f64; 3];

const STATIC_LAYER: &str = "static_world";
const CONTROL_POSITION_TOLERANCE_M: f64 = 0.5;
const STACK_AXIS_TOLERANCE_M: f64 = 0.25;

pub(super) fn check(
    areas: &[Area],
    evidence: Option<(&Path, &str)>,
) -> Result<ClearanceReport, Error> {
    let Some((path, digest)) = evidence else {
        return Ok(ClearanceReport::NotShown {
            reason: ClearanceReason::MissingGeometry,
        });
    };
    let file = std::fs::File::open(path)
        .map_err(|error| Error::InvalidGeometry(format!("{}: {error}", path.display())))?;
    check_ledger(&areas[0].route, digest, BufReader::new(file))
}

fn incomplete() -> ClearanceReport {
    ClearanceReport::NotShown {
        reason: ClearanceReason::IncompleteCoverage,
    }
}

#[derive(Deserialize)]
struct Header {
    event: String,
    schema_version: u32,
    geometry_query_version: Option<u32>,
    binding_state: Option<String>,
    title_build_id: Option<String>,
    area_id: Option<String>,
    route_digest: Option<String>,
    configured_route_digest: Option<String>,
    volume_count: Option<usize>,
}

impl Header {
    fn qualifies(&self, digest: &str) -> bool {
        self.event == "header"
            && self.schema_version == 2
            && self
                .geometry_query_version
                .is_some_and(|version| version > 0)
            && self.binding_state.as_deref() == Some("promoted")
            && self
                .title_build_id
                .as_ref()
                .is_some_and(|id| !id.trim().is_empty())
            && self.area_id.as_deref() == Some(DENSE_CITY_AREA)
            && self.route_digest.as_deref() == Some(digest)
            && self.configured_route_digest.as_deref() == Some(digest)
            && self.volume_count.is_some_and(|count| count > 0)
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Record {
    Control(Control),
    Tile(Tile),
    Volume(Observation),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ControlKind {
    Stack,
    OpenRoadFloor,
    ObstructedOverlap,
    EmptyOverlap,
    RadiusSweepHit,
    RadiusSweepMiss,
    ObstructedSweepStart,
    Unloaded,
}

const OTHER_CONTROLS: [ControlKind; 7] = [
    ControlKind::OpenRoadFloor,
    ControlKind::ObstructedOverlap,
    ControlKind::EmptyOverlap,
    ControlKind::RadiusSweepHit,
    ControlKind::RadiusSweepMiss,
    ControlKind::ObstructedSweepStart,
    ControlKind::Unloaded,
];

#[derive(Deserialize)]
struct Control {
    id: u64,
    kind: ControlKind,
    expected: ControlEvidence,
    observed: ControlEvidence,
    query: Option<ControlSweep>,
}

#[derive(Clone, Copy, Deserialize)]
struct ControlSweep {
    start_xyz: Point,
    end_xyz: Point,
    radius_m: f64,
}

impl ControlSweep {
    fn widens(self, narrower: Self) -> bool {
        finite(self.start_xyz)
            && finite(self.end_xyz)
            && self.start_xyz != self.end_xyz
            && self.start_xyz == narrower.start_xyz
            && self.end_xyz == narrower.end_xyz
            && narrower.radius_m > 0.0
            && self.radius_m > narrower.radius_m
            && self.radius_m.is_finite()
    }
}

#[derive(Deserialize)]
struct ControlEvidence {
    outcome: Outcome,
    readiness: Readiness,
    hits: Vec<Hit>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Completed,
    Miss,
    Unknown,
    Timeout,
    Unloaded,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Readiness {
    Verified,
    Unknown,
    Unloaded,
}

#[derive(Deserialize)]
struct Hit {
    xyz: Point,
    normal_xyz: Point,
    layer: String,
}

impl Hit {
    fn is_static(&self) -> bool {
        finite(self.xyz)
            && self.layer == STATIC_LAYER
            && (0.9..=1.1).contains(&norm(self.normal_xyz))
    }
}

impl Control {
    fn qualifies(&self) -> bool {
        use ControlKind::*;
        let (outcome, readiness, count) = match self.kind {
            Stack => (Outcome::Completed, Readiness::Verified, 2),
            OpenRoadFloor | ObstructedOverlap | RadiusSweepHit | ObstructedSweepStart => {
                (Outcome::Completed, Readiness::Verified, 1)
            }
            EmptyOverlap | RadiusSweepMiss => (Outcome::Miss, Readiness::Verified, 0),
            Unloaded => (Outcome::Unloaded, Readiness::Unloaded, 0),
        };
        let matching_result = [&self.expected, &self.observed]
            .into_iter()
            .all(|evidence| {
                evidence.outcome == outcome
                    && evidence.readiness == readiness
                    && evidence.hits.len() == count
            });
        if !matching_result {
            return false;
        }
        let hits_match =
            self.expected
                .hits
                .iter()
                .zip(&self.observed.hits)
                .all(|(expected, observed)| {
                    expected.is_static()
                        && observed.is_static()
                        && norm(difference(expected.xyz, observed.xyz))
                            <= CONTROL_POSITION_TOLERANCE_M
                        && dot(expected.normal_xyz, observed.normal_xyz) > 0.0
                });
        hits_match
            && [&self.expected, &self.observed]
                .into_iter()
                .all(|evidence| match self.kind {
                    Stack => {
                        let lower = &evidence.hits[0];
                        let upper = &evidence.hits[1];
                        xy_distance(lower.xyz, upper.xyz) <= STACK_AXIS_TOLERANCE_M
                            && upper.xyz[2] > lower.xyz[2]
                            && lower.normal_xyz[2] > 0.0
                            && upper.normal_xyz[2] < 0.0
                    }
                    OpenRoadFloor => evidence.hits[0].normal_xyz[2] > 0.0,
                    _ => true,
                })
    }
}

#[derive(Deserialize)]
struct Tile {
    id: u64,
    min_xy: [f64; 2],
    max_xy: [f64; 2],
    z_band_m: [f64; 2],
    layer: String,
    complete: bool,
}

impl Tile {
    fn certified_bounds(&self) -> Option<Bounds> {
        let bounds = Bounds {
            min: [self.min_xy[0], self.min_xy[1], self.z_band_m[0]],
            max: [self.max_xy[0], self.max_xy[1], self.z_band_m[1]],
        };
        (self.complete && self.layer == STATIC_LAYER && bounds.valid()).then_some(bounds)
    }
}

#[derive(Deserialize)]
struct Observation {
    volume: Volume,
    outcome: Outcome,
    reason: Option<String>,
    readiness: Readiness,
    hit: Option<Hit>,
    #[serde(default)]
    tile_ids: Vec<u64>,
}

#[derive(Deserialize)]
struct Volume {
    id: u64,
    kind: Kind,
    start_xyz: [f32; 3],
    end_xyz: [f32; 3],
    radius_m: f32,
    segment: Option<Segment>,
    start_overlap_id: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Sweep,
    Overlap,
}

#[derive(Clone, Copy, Deserialize)]
struct Segment {
    leg: usize,
    from_u: f64,
    to_u: f64,
}

impl Observation {
    fn clear_and_covered(&self, tiles: &HashMap<u64, Option<Bounds>>) -> bool {
        let volume = &self.volume;
        if self.outcome != Outcome::Miss
            || self.reason.is_some()
            || self.readiness != Readiness::Verified
            || self.hit.is_some()
            || !volume.radius_m.is_finite()
            || f64::from(volume.radius_m) < MIN_CLEARANCE_M
            || (volume.kind == Kind::Overlap && volume.start_overlap_id.is_some())
        {
            return false;
        }
        let bounds = volume.bounds();
        bounds.valid() && covered(bounds, &self.tile_ids, tiles)
    }
}

impl Volume {
    fn bounds(&self) -> Bounds {
        let start = self.start_xyz.map(f64::from);
        let end = self.end_xyz.map(f64::from);
        let radius = f64::from(self.radius_m);
        Bounds {
            min: std::array::from_fn(|axis| start[axis].min(end[axis]) - radius),
            max: std::array::from_fn(|axis| start[axis].max(end[axis]) + radius),
        }
    }

    fn covers_curve(&self, curve: &Curve, segment: Segment) -> bool {
        let bezier = curve.subcurve(segment.from_u, segment.to_u);
        let start = self.start_xyz.map(f64::from);
        let finish = self.end_xyz.map(f64::from);
        let axis = difference(finish, start);
        let length_squared = dot(axis, axis);
        // Distance to the chord is convex, so its maximum over the control hull bounds the curve.
        let deviation = bezier.into_iter().fold(0.0_f64, |bound, point| {
            let u = if length_squared == 0.0 {
                0.0
            } else {
                (dot(difference(point, start), axis) / length_squared).clamp(0.0, 1.0)
            };
            bound.max(norm(difference(point, lerp(start, finish, u))))
        });
        f64::from(self.radius_m) >= MIN_CLEARANCE_M + deviation + curve.roundoff_m
    }
}

#[derive(Clone, Copy)]
struct Bounds {
    min: Point,
    max: Point,
}

impl Bounds {
    fn valid(self) -> bool {
        finite(self.min) && finite(self.max) && (0..3).all(|axis| self.min[axis] < self.max[axis])
    }

    fn subtract(mut self, other: Self, remaining: &mut Vec<Self>) {
        let intersection = Self {
            min: std::array::from_fn(|axis| self.min[axis].max(other.min[axis])),
            max: std::array::from_fn(|axis| self.max[axis].min(other.max[axis])),
        };
        if !intersection.valid() {
            remaining.push(self);
            return;
        }
        for axis in 0..3 {
            if self.min[axis] < intersection.min[axis] {
                let mut piece = self;
                piece.max[axis] = intersection.min[axis];
                remaining.push(piece);
                self.min[axis] = intersection.min[axis];
            }
            if self.max[axis] > intersection.max[axis] {
                let mut piece = self;
                piece.min[axis] = intersection.max[axis];
                remaining.push(piece);
                self.max[axis] = intersection.max[axis];
            }
        }
    }
}

fn covered(bounds: Bounds, ids: &[u64], tiles: &HashMap<u64, Option<Bounds>>) -> bool {
    let mut remaining = vec![bounds];
    for id in ids {
        let Some(Some(tile)) = tiles.get(id) else {
            return false;
        };
        let mut next = Vec::new();
        for piece in remaining {
            piece.subtract(*tile, &mut next);
        }
        remaining = next;
    }
    remaining.is_empty()
}

struct Curve {
    control: [Point; 4],
    roundoff_m: f64,
}

impl Curve {
    fn new(route: &[Waypoint], leg: usize) -> Option<Self> {
        let start = route[leg].at.map(f64::from);
        let finish = route[leg + 1].at.map(f64::from);
        let span = f64::from(route[leg + 1].seconds);
        let start_tangent = knot_velocity(route, leg).map(|axis| f64::from(axis) * span);
        let end_tangent = knot_velocity(route, leg + 1).map(|axis| f64::from(axis) * span);
        let control = [
            start,
            std::array::from_fn(|axis| start[axis] + start_tangent[axis] / 3.0),
            std::array::from_fn(|axis| finish[axis] - end_tangent[axis] / 3.0),
            finish,
        ];
        // Bound the runtime f32 Hermite basis, products and sums over 0 <= u <= 1.
        let roundoff_m = 64.0
            * f64::from(f32::EPSILON)
            * (norm(start) + norm(finish) + norm(start_tangent) + norm(end_tangent));
        control.into_iter().all(finite).then_some(Self {
            control,
            roundoff_m,
        })
    }

    fn subcurve(&self, from: f64, to: f64) -> [Point; 4] {
        let (left, _) = split(self.control, to);
        split(left, from / to).1
    }
}

fn knot_velocity(route: &[Waypoint], knot: usize) -> [f32; 3] {
    // Mirrors flight::rates: the first knot rests only when the route starts with a hold, otherwise it starts at the first leg's speed.
    if knot == 0 {
        if route[0].seconds > 0.0 {
            return [0.0; 3];
        }
        return std::array::from_fn(|axis| {
            (route[1].at[axis] - route[0].at[axis]) / route[1].seconds
        });
    }
    if knot + 1 == route.len() {
        return [0.0; 3];
    }
    // Local time lands exactly at u = 0 of the outgoing leg and keeps both tangent neighbors.
    let mut neighbors = [
        route[knot - 1].clone(),
        route[knot].clone(),
        route[knot + 1].clone(),
    ];
    neighbors[0].seconds = 0.0;
    pose(&neighbors, neighbors[1].seconds).velocity
}

fn split([a, b, c, d]: [Point; 4], u: f64) -> ([Point; 4], [Point; 4]) {
    let ab = lerp(a, b, u);
    let bc = lerp(b, c, u);
    let cd = lerp(c, d, u);
    let left = lerp(ab, bc, u);
    let right = lerp(bc, cd, u);
    let point = lerp(left, right, u);
    ([a, ab, left, point], [point, right, cd, d])
}

fn difference(a: Point, b: Point) -> Point {
    std::array::from_fn(|axis| a[axis] - b[axis])
}

fn lerp(a: Point, b: Point, u: f64) -> Point {
    std::array::from_fn(|axis| a[axis] + (b[axis] - a[axis]) * u)
}

fn finite(point: Point) -> bool {
    point.into_iter().all(f64::is_finite)
}

fn dot(a: Point, b: Point) -> f64 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}

fn norm(point: Point) -> f64 {
    dot(point, point).sqrt()
}

fn xy_distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn check_ledger(
    route: &[Waypoint],
    digest: &str,
    reader: impl BufRead,
) -> Result<ClearanceReport, Error> {
    let mut lines = reader.lines();
    let Some(header) = lines.next() else {
        return Ok(incomplete());
    };
    let header: Header = decode(header, 1)?;
    if !header.qualifies(digest) {
        return Ok(incomplete());
    }

    let mut controls = HashSet::new();
    let mut other_controls = HashMap::new();
    let mut stacks = Vec::new();
    let mut tiles = HashMap::new();
    let mut volume_ids = HashSet::new();
    let mut observations = Vec::new();
    for (index, line) in lines.enumerate() {
        match decode(line, index + 2)? {
            Record::Control(control) => {
                if !control.qualifies() || !controls.insert(control.id) {
                    return Ok(incomplete());
                }
                if control.kind == ControlKind::Stack {
                    let site = control.observed.hits[0].xyz;
                    if stacks.iter().any(|&other| {
                        xy_distance(site, other) <= 2.0 * CONTROL_POSITION_TOLERANCE_M
                    }) {
                        return Ok(incomplete());
                    }
                    stacks.push(site);
                } else if other_controls.insert(control.kind, control.query).is_some() {
                    return Ok(incomplete());
                }
            }
            Record::Tile(tile) => {
                if tiles.insert(tile.id, tile.certified_bounds()).is_some() {
                    return Ok(incomplete());
                }
            }
            Record::Volume(observation) => {
                if !volume_ids.insert(observation.volume.id) {
                    return Ok(incomplete());
                }
                observations.push(observation);
            }
        }
    }
    let bracketed_radius = matches!(
        (
            other_controls.get(&ControlKind::RadiusSweepHit),
            other_controls.get(&ControlKind::RadiusSweepMiss),
        ),
        (Some(Some(hit)), Some(Some(miss))) if hit.widens(*miss)
    );
    if stacks.len() < 3
        || !OTHER_CONTROLS
            .iter()
            .all(|kind| other_controls.contains_key(kind))
        || !bracketed_radius
        || header.volume_count != Some(observations.len())
        || !observations
            .iter()
            .all(|item| item.clear_and_covered(&tiles))
        || !route_covered(route, &observations)
    {
        return Ok(incomplete());
    }
    Ok(ClearanceReport::Shown {
        min_clearance_m: MIN_CLEARANCE_M,
    })
}

fn decode<T: serde::de::DeserializeOwned>(
    line: std::io::Result<String>,
    number: usize,
) -> Result<T, Error> {
    let line = line.map_err(|error| Error::InvalidGeometry(format!("line {number}: {error}")))?;
    serde_json::from_str(&line)
        .map_err(|error| Error::InvalidGeometry(format!("line {number}: {error}")))
}

fn route_covered(route: &[Waypoint], observations: &[Observation]) -> bool {
    let mut overlaps = HashMap::<u64, &Volume>::new();
    let (mut leg, mut from) = (0, 0.0);
    let mut curve = Curve::new(route, leg);
    for item in observations {
        let volume = &item.volume;
        if volume.kind == Kind::Overlap {
            if volume.start_xyz != volume.end_xyz {
                return false;
            }
            overlaps.insert(volume.id, volume);
            if volume.segment.is_none() {
                continue;
            }
        } else {
            let Some(overlap) = volume.start_overlap_id.and_then(|id| overlaps.get(&id)) else {
                return false;
            };
            if volume.start_xyz == volume.end_xyz
                || overlap.start_xyz != volume.start_xyz
                || overlap.radius_m < volume.radius_m
            {
                return false;
            }
        }
        let (Some(segment), Some(current)) = (volume.segment, curve.as_ref()) else {
            return false;
        };
        if segment.leg != leg
            || segment.from_u != from
            || !(from < segment.to_u && segment.to_u <= 1.0)
            || !volume.covers_curve(current, segment)
        {
            return false;
        }
        from = segment.to_u;
        if from == 1.0 {
            leg += 1;
            from = 0.0;
            curve = (leg + 1 < route.len())
                .then(|| Curve::new(route, leg))
                .flatten();
        }
    }
    leg + 1 == route.len()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::flight_check::parse_route;

    const ROUTE: &str = "player 0 0 0\na 0 0 0 0 0 3\nb 20 0 0 0 0 20";

    fn hit(xyz: Point, up: f64) -> Value {
        json!({"xyz": xyz, "normal_xyz": [0.0, 0.0, up], "layer": "static_world"})
    }

    fn control(id: u64, kind: &str, outcome: &str, readiness: &str, hits: Vec<Value>) -> Value {
        let evidence = json!({"outcome": outcome, "readiness": readiness, "hits": hits});
        let mut row = json!({"event": "control", "id": id, "kind": kind, "expected": evidence, "observed": evidence});
        if matches!(kind, "radius_sweep_hit" | "radius_sweep_miss") {
            let radius = if kind == "radius_sweep_hit" { 2.0 } else { 1.0 };
            row["query"] = json!({"start_xyz": [0.0, 0.0, 0.0], "end_xyz": [5.0, 0.0, 0.0], "radius_m": radius});
        }
        row
    }

    fn volume(id: u64, kind: &str, start: Point, end: Point) -> Value {
        json!({
            "event": "volume",
            "volume": {"id": id, "kind": kind, "start_xyz": start, "end_xyz": end, "radius_m": 3.01},
            "outcome": "miss", "readiness": "verified", "hit": null, "tile_ids": [1, 2]
        })
    }

    fn tile(id: u64, start_x: f64, end_x: f64) -> Value {
        json!({
            "event": "tile", "id": id, "min_xy": [start_x, -4.0], "max_xy": [end_x, 4.0],
            "z_band_m": [-4.0, 4.0], "layer": "static_world", "complete": true,
        })
    }

    fn ledger(digest: &str) -> Vec<Value> {
        let mut rows = vec![json!({
            "event": "header", "schema_version": 2, "geometry_query_version": 1,
            "binding_state": "promoted", "title_build_id": "fixture",
            "area_id": DENSE_CITY_AREA, "route_digest": digest, "configured_route_digest": digest,
            "volume_count": 2,
        })];
        for id in 0..3 {
            let x = id as f64 * 10.0;
            rows.push(control(
                id,
                "stack",
                "completed",
                "verified",
                vec![hit([x, 0.0, 0.0], 1.0), hit([x, 0.0, 5.0], -1.0)],
            ));
        }
        for kind in [
            "open_road_floor",
            "obstructed_overlap",
            "radius_sweep_hit",
            "obstructed_sweep_start",
        ] {
            rows.push(control(
                rows.len() as u64,
                kind,
                "completed",
                "verified",
                vec![hit([0.0; 3], 1.0)],
            ));
        }
        for kind in ["empty_overlap", "radius_sweep_miss"] {
            rows.push(control(rows.len() as u64, kind, "miss", "verified", vec![]));
        }
        rows.push(control(
            rows.len() as u64,
            "unloaded",
            "unloaded",
            "unloaded",
            vec![],
        ));
        rows.extend([tile(1, -4.0, 10.0), tile(2, 10.0, 24.0)]);
        rows.push(volume(1, "overlap", [0.0; 3], [0.0; 3]));
        let mut sweep = volume(2, "sweep", [0.0; 3], [20.0, 0.0, 0.0]);
        sweep["volume"]["start_overlap_id"] = json!(1);
        sweep["volume"]["segment"] = json!({"leg": 0, "from_u": 0.0, "to_u": 1.0});
        rows.push(sweep);
        rows
    }

    fn verdict(route: &str, rows: &[Value]) -> ClearanceReport {
        let areas = parse_route(route).unwrap();
        let digest = crate::route::flight::benchmark_route_hash(route.as_bytes());
        let jsonl = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        check_ledger(&areas[0].route, &digest, jsonl.as_bytes()).unwrap()
    }

    #[test]
    fn qualification_requires_clear_complete_sweeps_and_certified_tile_seams() {
        let digest = crate::route::flight::benchmark_route_hash(ROUTE.as_bytes());
        let complete = ledger(&digest);
        assert!(matches!(
            verdict(ROUTE, &complete),
            ClearanceReport::Shown {
                min_clearance_m: 3.0
            }
        ));

        for fault in [
            "v1",
            "unknown",
            "unverified_binding",
            "unpromoted",
            "timeout",
            "hit",
            "missing_volume",
            "duplicate_volume",
            "missing_overlap",
            "route_gap",
            "tile_gap",
            "vertical_gap",
            "uncertified_tile",
            "unknown_tile",
            "failed_control",
            "missing_control",
            "different_sweep_control_paths",
            "duplicate_stack",
            "wrong_route",
            "wrong_configured_route",
        ] {
            let mut rows = complete.clone();
            let sweep = rows.len() - 1;
            let second_tile = sweep - 2;
            match fault {
                "v1" => rows[0]["schema_version"] = json!(1),
                "unknown" | "timeout" => rows[sweep]["outcome"] = json!(fault),
                "unverified_binding" => rows[sweep]["reason"] = json!(fault),
                "unpromoted" => rows[0]["binding_state"] = json!("unverified_binding"),
                "hit" => {
                    rows[sweep]["outcome"] = json!("completed");
                    rows[sweep]["hit"] = hit([10.0, 0.0, 2.0], -1.0);
                }
                "missing_volume" => {
                    rows.pop();
                }
                "duplicate_volume" => rows[sweep]["volume"]["id"] = json!(1),
                "missing_overlap" => rows[sweep]["volume"]["start_overlap_id"] = json!(3),
                "route_gap" => rows[sweep]["volume"]["segment"]["to_u"] = json!(0.99),
                "tile_gap" => rows[second_tile]["min_xy"][0] = json!(10.01),
                "vertical_gap" => rows[second_tile]["z_band_m"][1] = json!(3.0),
                "uncertified_tile" => rows[second_tile]["complete"] = json!(false),
                "unknown_tile" => rows[sweep]["tile_ids"] = json!([1, 3]),
                "failed_control" => {
                    rows[1]["observed"]["hits"][1]["normal_xyz"] = json!([0.0, 0.0, 1.0])
                }
                "missing_control" => {
                    rows.remove(4);
                }
                "different_sweep_control_paths" => {
                    rows.iter_mut()
                        .find(|row| row["kind"] == "radius_sweep_miss")
                        .unwrap()["query"]["end_xyz"][1] = json!(1.0);
                }
                "duplicate_stack" => {
                    rows[2]["expected"] = rows[1]["expected"].clone();
                    rows[2]["observed"] = rows[1]["observed"].clone();
                }
                "wrong_route" => rows[0]["route_digest"] = json!("a".repeat(64)),
                "wrong_configured_route" => rows[0]["configured_route_digest"] = json!(null),
                _ => unreachable!(),
            }
            assert!(
                matches!(
                    verdict(ROUTE, &rows),
                    ClearanceReport::NotShown {
                        reason: ClearanceReason::IncompleteCoverage
                    }
                ),
                "{fault}"
            );
        }
    }

    #[test]
    fn knot_velocity_starts_the_first_leg_like_the_flown_curve() {
        // A zero-hold route starts at the first leg's speed; a held route and the last knot rest.
        let cases = [
            ("no hold", 0.0, 0, [1.0, 0.0, 0.0]),
            ("hold", 3.0, 0, [0.0; 3]),
            ("last", 0.0, 1, [0.0; 3]),
        ];
        for (name, first_seconds, knot, want) in cases {
            let text = format!("player 0 0 0\na 0 0 0 0 0 {first_seconds}\nb 20 0 0 0 0 20");
            let areas = parse_route(&text).unwrap();
            let route = &areas[0].route;
            assert_eq!(route.len(), 2, "{name}");
            assert_eq!(route[0].at, [0.0; 3], "{name}");
            assert_eq!(route[1].at, [20.0, 0.0, 0.0], "{name}");
            // The rule keys on the first waypoint's hold, so pin the parsed value too.
            assert_eq!(route[0].seconds, first_seconds, "{name}");

            let got = knot_velocity(route, knot);

            for (axis, (got, want)) in got.into_iter().zip(want).enumerate() {
                assert!(
                    (got - want).abs() < 1e-6,
                    "{name}: axis {axis} got {got}, want {want}"
                );
            }
        }
    }

    #[test]
    fn matching_waypoint_endpoints_cannot_certify_a_bowed_hermite_leg() {
        let route = format!("{ROUTE}\nc 40 20 0 0 0 20");
        let digest = crate::route::flight::benchmark_route_hash(route.as_bytes());
        let mut rows = ledger(&digest);
        let mut second_sweep = volume(4, "sweep", [20.0, 0.0, 0.0], [40.0, 20.0, 0.0]);
        second_sweep["volume"]["start_overlap_id"] = json!(3);
        second_sweep["volume"]["segment"] = json!({"leg": 1, "from_u": 0.0, "to_u": 1.0});
        rows[0]["volume_count"] = json!(4);
        rows[12]["max_xy"] = json!([44.0, 24.0]);
        rows.push(volume(3, "overlap", [20.0, 0.0, 0.0], [20.0, 0.0, 0.0]));
        rows.push(second_sweep);

        let result = verdict(&route, &rows);

        assert!(matches!(
            result,
            ClearanceReport::NotShown {
                reason: ClearanceReason::IncompleteCoverage
            }
        ));
    }
}
