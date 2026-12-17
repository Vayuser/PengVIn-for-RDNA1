use super::{Area, DENSE_CITY_POLYGONS_M, Error, MotionReport, Pose, SPEED_GRACE_S, pose};
use crate::route::flight::measurement;

pub(super) const MAX_STEP_S: f64 = 0.025;
const MAX_INTERVALS: usize = 1_000_000;

pub(super) fn check(areas: &[Area]) -> Result<MotionReport, Error> {
    let [area] = areas else {
        return Err(Error::InvalidRoute(
            "expected one continuous flight area".into(),
        ));
    };
    let route = &area.route;
    let window = measurement(route).map_err(Error::InvalidRoute)?;
    let duration = window.end - window.start;
    let hold = f64::from(route[0].seconds);
    if duration < 2.0 * SPEED_GRACE_S {
        return Err(Error::InvalidRoute("flight has no cruise interval".into()));
    }

    let mut report = MotionReport {
        distance_m: 0.0,
        dense_city_distance_m: 0.0,
        mean_speed_mps: 0.0,
        min_cruise_speed_mps: f64::INFINITY,
        max_lateral_accel_mps2: 0.0,
        max_lateral_jerk_mps3: 0.0,
        max_yaw_accel_deg_s2: 0.0,
    };
    let mut time = hold;
    let mut previous_pose = pose(route, hold as f32);
    let mut previous_rate: Option<Rate> = None;
    let mut intervals = 0;
    for waypoint in &route[1..] {
        let span = f64::from(waypoint.seconds);
        let steps = (span / MAX_STEP_S).ceil() as usize;
        if steps > MAX_INTERVALS - intervals {
            return Err(Error::InvalidRoute(
                "flight exceeds the motion sampling budget".into(),
            ));
        }
        intervals += steps;
        let dt = span / steps as f64;
        for step in 1..=steps {
            let from = time + (step - 1) as f64 * dt;
            let to = if step == steps {
                time + span
            } else {
                time + step as f64 * dt
            };
            let t = to as f32;
            if t <= from as f32 {
                return Err(Error::InvalidRoute(
                    "motion samples collapse at runtime time precision".into(),
                ));
            }
            let next_pose = pose(route, t);
            let start = xy(previous_pose.at);
            let end = xy(next_pose.at);
            let displacement = subtract(end, start);
            let distance = magnitude(displacement);
            if time >= window.start && time < window.end {
                report.distance_m += distance;
                let city_fraction: f64 = DENSE_CITY_POLYGONS_M
                    .iter()
                    .map(|polygon| rectangle_fraction(start, displacement, polygon[0], polygon[2]))
                    .sum();
                report.dense_city_distance_m += distance * city_fraction;
            }

            if (window.start + SPEED_GRACE_S..=window.end - SPEED_GRACE_S).contains(&to) {
                report.min_cruise_speed_mps = report
                    .min_cruise_speed_mps
                    .min(magnitude(xy(next_pose.velocity)));
            }

            let rate = Rate::between(from, to, previous_pose, next_pose)?;
            report.max_lateral_accel_mps2 = report.max_lateral_accel_mps2.max(rate.lateral_max);
            if let Some(previous) = previous_rate {
                let yaw_accel = (rate.yaw - previous.yaw) / (rate.time - previous.time);
                report.max_yaw_accel_deg_s2 = report.max_yaw_accel_deg_s2.max(yaw_accel.abs());
                let jerk =
                    (rate.lateral_signed - previous.lateral_signed) / (rate.time - previous.time);
                report.max_lateral_jerk_mps3 = report.max_lateral_jerk_mps3.max(jerk.abs());
            }
            previous_rate = Some(rate);
            previous_pose = next_pose;
        }
        time += span;
    }

    for t in [window.start + SPEED_GRACE_S, window.end - SPEED_GRACE_S] {
        let velocity = xy(pose(route, t as f32).velocity);
        report.min_cruise_speed_mps = report.min_cruise_speed_mps.min(magnitude(velocity));
    }
    report.mean_speed_mps = report.distance_m / duration;
    Ok(report)
}

struct Rate {
    time: f64,
    yaw: f64,
    lateral_signed: f64,
    lateral_max: f64,
}

impl Rate {
    fn between(from: f64, to: f64, start: Pose, end: Pose) -> Result<Self, Error> {
        if start
            .at
            .into_iter()
            .chain(end.at)
            .chain(start.velocity)
            .chain(end.velocity)
            .chain([start.heading, end.heading])
            .any(|value| !value.is_finite())
        {
            return Err(Error::InvalidRoute("non-finite runtime camera pose".into()));
        }
        let dt = to - from;
        let before = xy(start.velocity);
        let after = xy(end.velocity);
        let accel = subtract(after, before).map(|axis| axis / dt);
        let velocity = std::array::from_fn(|axis| before[axis].midpoint(after[axis]));
        let lateral_signed = signed_lateral(velocity, accel);
        let heading_delta = f64::from(end.heading) - f64::from(start.heading);
        Ok(Self {
            time: from.midpoint(to),
            yaw: ((heading_delta + 180.0).rem_euclid(360.0) - 180.0) / dt,
            lateral_signed,
            lateral_max: lateral_signed
                .abs()
                .max(signed_lateral(before, accel).abs())
                .max(signed_lateral(after, accel).abs()),
        })
    }
}

fn xy([x, y, _]: [f32; 3]) -> [f64; 2] {
    [f64::from(x), f64::from(y)]
}

fn subtract([x, y]: [f64; 2], [a, b]: [f64; 2]) -> [f64; 2] {
    [x - a, y - b]
}

fn magnitude([x, y]: [f64; 2]) -> f64 {
    x.hypot(y)
}

fn signed_lateral([x, y]: [f64; 2], [ax, ay]: [f64; 2]) -> f64 {
    let speed = x.hypot(y);
    if speed == 0.0 {
        0.0
    } else {
        (x * ay - y * ax) / speed
    }
}

fn rectangle_fraction(start: [f64; 2], delta: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    let mut enter = 0.0_f64;
    let mut exit = 1.0_f64;
    for axis in 0..2 {
        if delta[axis] == 0.0 {
            if !(min[axis]..=max[axis]).contains(&start[axis]) {
                return 0.0;
            }
        } else {
            let a = (min[axis] - start[axis]) / delta[axis];
            let b = (max[axis] - start[axis]) / delta[axis];
            enter = enter.max(a.min(b));
            exit = exit.min(a.max(b));
        }
    }
    (exit - enter).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flight_check::parse_route;

    #[test]
    fn measured_distance_excludes_moving_warmup_and_cooldown_but_motion_includes_them() {
        let areas = parse_route(
            "player -200 0 0
             start -200 0 2 -100 0 0
             measured 0 0 2 0 0 5
             cooldown 1000 0 2 0 0 25
             end 1200 0 2 100 0 5",
        )
        .unwrap();
        let report = check(&areas).unwrap();
        assert!((report.distance_m - 1000.0).abs() < 0.01);
        assert!((report.dense_city_distance_m - 520.0).abs() < 0.01);
        assert!((report.mean_speed_mps - 40.0).abs() < 0.01);
        assert!((report.min_cruise_speed_mps - 40.0).abs() < 0.01);
        assert!(report.max_yaw_accel_deg_s2 > 10.0);
    }

    #[test]
    fn straight_route_clips_both_city_rectangles_and_unwraps_yaw() {
        let areas =
            parse_route("player -1500 500 0\na -1500 500 2 179 0 300\nb 2500 500 2 -179 0 20")
                .unwrap();

        let report = check(&areas).unwrap();

        assert!((report.distance_m - 4000.0).abs() < 0.01);
        assert!((report.dense_city_distance_m - 3120.0).abs() < 0.01);
        assert!((report.mean_speed_mps - 200.0).abs() < 0.01);
        assert!((report.min_cruise_speed_mps - 288.0).abs() < 0.01);
        assert_eq!(report.max_lateral_accel_mps2, 0.0);
        assert_eq!(report.max_lateral_jerk_mps3, 0.0);
        assert!(report.max_yaw_accel_deg_s2 < 0.3);
    }

    #[test]
    fn a_waypoint_join_contributes_to_lateral_jerk() {
        let areas =
            parse_route("player 0 0 0\na 0 0 0 0 0 3\nb 100 0 0 0 0 10\nc 200 200 0 0 0 20")
                .unwrap();

        let report = check(&areas).unwrap();

        assert!(report.max_lateral_accel_mps2 > 3.0);
        assert!(report.max_lateral_jerk_mps3 > 100.0);
    }
}
