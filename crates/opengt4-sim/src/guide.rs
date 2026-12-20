//! A timed lead car for the no-passing tests. Its trajectory is independent
//! of the opponent models available in a particular personal pack.
use crate::race::Racer;
use opengt4_formats::math::{add, length, normalize, scale_v3, sub, Vec3};
use opengt4_formats::runway::Runway;
use std::collections::{BinaryHeap, HashMap};

const LEAD: f32 = 18.0;
const CLEARANCE: f32 = 1.35;

struct Point {
    pos: Vec3,
    progress: f32,
    speed: f32,
    time: f32,
}

pub(crate) struct GuideLap {
    start: f32,
    points: Vec<Point>,
    pub(crate) crossing_time: f32,
}

fn ground(rw: &Runway, [x, y, z]: Vec3) -> Option<Vec3> {
    if rw.road_tris.is_empty() {
        return Some([x, y, z]);
    }
    let h = rw.sample_ground(x, z, y)?;
    if !h.surface.is_drivable()
        || (h.y - y).abs() >= 2.0
        || rw.resolve_walls(x, z, h.y, CLEARANCE).is_some()
    {
        return None;
    }
    // Leave a margin for the chord between two neighbouring samples.
    for (dx, dz) in [(0.65, 0.), (-0.65, 0.), (0., 0.65), (0., -0.65)] {
        let edge = rw.sample_ground(x + dx, z + dz, h.y)?;
        if !edge.surface.is_drivable() || (edge.y - h.y).abs() > 2.0 {
            return None;
        }
    }
    Some([x, h.y, z])
}

fn clear(rw: &Runway, a: Vec3, b: Vec3) -> bool {
    let d = sub(b, a);
    if rw
        .resolve_walls_swept(a[0], a[2], b[0], b[2], (a[1] + b[1]) * 0.5, 1.0)
        .is_some()
    {
        return false;
    }
    let steps = (length(d) / 0.45).ceil() as usize;
    if steps > 20 {
        return false;
    }
    (1..steps).all(|i| ground(rw, add(a, scale_v3(d, i as f32 / steps as f32))).is_some())
}

// Local A* over the collision surface, only for disconnected pieces of the
// coarse ribbon. Use the preceding height as the deck hint at every step.
fn detour(rw: &Runway, points: &[Point], first: usize, last: usize) -> Option<(usize, Vec<Vec3>)> {
    let start = points[first].pos;
    let goal = points[last].pos;
    const GRID: f32 = 1.5;
    type Cell = (i32, i32);
    let mut frontier = BinaryHeap::new();
    let mut visits = HashMap::<Cell, (i32, Cell, Vec3)>::new();
    let origin = (0, 0);
    // The first paved point after a split can belong to a parallel road.
    // Index downstream landing points and find a connected one in one search.
    let mut targets = HashMap::<Cell, Vec<usize>>::new();
    for (idx, p) in points.iter().enumerate().skip(last).take(360) {
        let x = ((p.pos[0] - start[0]) / GRID).round() as i32;
        let z = ((p.pos[2] - start[2]) / GRID).round() as i32;
        targets.entry((x, z)).or_default().push(idx);
    }
    visits.insert(origin, (0, origin, start));
    frontier.push((0, 0, origin));
    while let Some((_, cost, cell)) = frontier.pop() {
        let (best, _, p) = visits[&cell];
        if best != cost {
            continue;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                let Some(indices) = targets.get(&(cell.0 + dx, cell.1 + dz)) else {
                    continue;
                };
                for &idx in indices {
                    let landing = points[idx].pos;
                    let span = points[idx].progress - points[first].progress;
                    let travelled = cost as f32 * 0.01;
                    if travelled < span * 0.55 - 8.
                        || travelled > span * 1.28 + 8.
                        || length(sub(p, landing)) >= 3.0
                        || ground(rw, landing).is_none()
                        || !clear(rw, p, landing)
                    {
                        continue;
                    }
                    let mut path = vec![landing];
                    let mut c = cell;
                    while c != origin {
                        let (_, parent, pos) = visits[&c];
                        path.push(pos);
                        c = parent;
                    }
                    path.push(start);
                    path.reverse();
                    return Some((idx, path));
                }
            }
        }
        if visits.len() > 12000 {
            break;
        }
        for dx in -1..=1 {
            for dz in -1..=1 {
                let next = (cell.0 + dx, cell.1 + dz);
                let new_cost = cost + if dx * dz == 0 { 150 } else { 212 };
                if visits.get(&next).is_some_and(|v| v.0 <= new_cost) {
                    continue;
                }
                let probe = [
                    start[0] + GRID * next.0 as f32,
                    p[1],
                    start[2] + GRID * next.1 as f32,
                ];
                let remaining = length(sub(probe, goal));
                if new_cost > 90000 {
                    continue;
                }
                let Some(q) = ground(rw, probe) else {
                    continue;
                };
                if (q[1] - p[1]).abs() > 0.9 || !clear(rw, p, q) {
                    continue;
                }
                visits.insert(next, (new_cost, cell, q));
                frontier.push((-new_cost - (remaining * 100.) as i32, new_cost, next));
            }
        }
    }
    None
}

fn repair(rw: &Runway, points: &mut [Point]) -> bool {
    // Expand each gap to nearby trustworthy anchors. Join adjacent errors
    // before searching so a short parallel service road cannot become a goal.
    let n = points.len();
    let mut gaps: Vec<(usize, usize)> = Vec::new();
    for i in 0..n {
        let mut valid = false;
        if let Some(pos) = ground(rw, points[i].pos) {
            points[i].pos = pos;
            valid = i == 0
                || (length(sub(pos, points[i - 1].pos)) < 3.5 && clear(rw, points[i - 1].pos, pos));
        }
        if valid {
            continue;
        }
        let a = i.saturating_sub(12);
        let b = (i + 12).min(n - 1);
        if let Some(last) = gaps.last_mut().filter(|g| g.1 >= a) {
            last.1 = b;
        } else {
            gaps.push((a, b));
        }
    }
    let mut covered = 0;
    let mut previous_anchor = 0;
    for (a, b) in gaps {
        if b <= covered {
            continue;
        }
        let a = a.max(covered);
        let Some((a, b, route)) = std::iter::once(a)
            .chain(std::iter::once(previous_anchor).filter(|&i| i < a && b - i < 380))
            .find_map(|begin| detour(rw, points, begin, b).map(|(end, path)| (begin, end, path)))
        else {
            return false;
        };
        previous_anchor = a;
        covered = b;
        let mut meters = vec![0.0];
        for pair in route.windows(2) {
            meters.push(meters.last().copied().unwrap() + length(sub(pair[1], pair[0])));
        }
        for (i, point) in points[a + 1..b].iter_mut().enumerate() {
            let d = meters[meters.len() - 1] * (i + 1) as f32 / (b - a) as f32;
            let j = meters
                .partition_point(|&m| m < d)
                .clamp(1, meters.len() - 1);
            let t = (d - meters[j - 1]) / (meters[j] - meters[j - 1]).max(0.001);
            point.pos = add(route[j - 1], scale_v3(sub(route[j], route[j - 1]), t));
        }
    }
    // Round both grid corners and abrupt changes of direction in the source.
    for _ in 0..5 {
        for i in 1..n - 1 {
            let a = points[i - 1].pos;
            let b = points[i].pos;
            let c = points[i + 1].pos;
            let mid = scale_v3(add(a, c), 0.5);
            let shift = scale_v3(sub(mid, b), 0.5);
            if length(shift) < 0.01 {
                continue;
            }
            if let Some(p) = ground(rw, add(b, shift)) {
                if clear(rw, a, p) && clear(rw, p, c) {
                    points[i].pos = p;
                }
            }
        }
    }
    true
}

/// A displaced rolling start can put the nominal reference across a wall.
/// Reuse the connected-ground search on a uniform distance grid, then retain
/// the original time samples and the selected car's actual starting position.
pub(crate) fn align_reference(
    rw: &Runway,
    start: Vec3,
    start_v: f32,
    distance: f32,
    samples: &mut [crate::ghost::GhostSample],
) -> bool {
    let Some(first) = samples.first() else {
        return false;
    };
    if length(sub(first.pos, start)) < 4.0 || samples.len() < 3 || rw.road_tris.is_empty() {
        return true;
    }
    if !(10.0..=100000.0).contains(&distance) {
        return false;
    }
    let count = (distance / 2.0).ceil() as usize;
    let mut points = Vec::with_capacity(count + 1);
    for i in 0..=count {
        let progress = distance * i as f32 / count as f32;
        let Some(p) = rw.sample_ribbon_at(start_v + progress) else {
            return false;
        };
        points.push(Point {
            pos: p.center,
            progress,
            speed: 0.,
            time: 0.,
        });
    }
    points[0].pos = start;
    if !repair(rw, &mut points) {
        return false;
    }
    let mut accumulated = 0.;
    for i in 1..=count {
        let a = &points[i - 1];
        let b = &points[i];
        let curvature = rw
            .sample_ribbon_at(start_v + b.progress)
            .map_or(0., |p| p.curvature);
        accumulated += length(sub(b.pos, a.pos)) * (1. + curvature * 48.).sqrt();
        points[i].time = accumulated;
    }
    let duration = samples[samples.len() - 1].t.max(0.001);
    for p in samples {
        let at = p.t * accumulated / duration;
        let j = points.partition_point(|p| p.time < at).clamp(1, count);
        let (a, b) = (&points[j - 1], &points[j]);
        let dir = sub(b.pos, a.pos);
        p.pos = add(
            a.pos,
            scale_v3(
                dir,
                ((at - a.time) / (b.time - a.time).max(0.001)).clamp(0., 1.),
            ),
        );
        p.yaw = dir[0].atan2(dir[2]);
    }
    true
}

impl GuideLap {
    pub(crate) fn new(rw: &Runway, start: f32, distance: f32, gold: f32) -> Option<Self> {
        if !(5.0..=3600.).contains(&gold) || !(50.0..=100000.).contains(&distance) {
            return None;
        }
        let timed_steps = (distance / 2.0).ceil() as usize;
        // Continue into a braking zone after the finish instead of stopping
        // on the racing line as soon as the reference time expires.
        let steps = timed_steps + (timed_steps / 5).min(120);
        let mut points = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let progress = LEAD + distance * i as f32 / timed_steps as f32;
            let p = rw.sample_ribbon_at(start + progress)?;
            points.push(Point {
                pos: p.center,
                progress,
                speed: 75.,
                time: 0.,
            });
        }
        if !repair(rw, &mut points) {
            return None;
        }
        // Curvature sets the corner speed. Forward and backward passes bound
        // acceleration and braking before fitting elapsed time to the medal.
        for i in 1..steps {
            let a = points[i.saturating_sub(4)].pos;
            let b = points[i].pos;
            let c = points[(i + 4).min(steps)].pos;
            let u = sub(b, a);
            let v = sub(c, b);
            let curvature = 2. * (u[0] * v[2] - u[2] * v[0]).abs()
                / (length(u) * length(v) * length(sub(c, a))).max(0.1);
            points[i].speed = (9.0 / curvature.max(0.001)).sqrt().clamp(7., 75.);
        }
        points[0].speed = 0.;
        for i in 1..=steps {
            let d = length(sub(points[i].pos, points[i - 1].pos));
            points[i].speed = points[i]
                .speed
                .min((points[i - 1].speed.powi(2) + 2. * 4.5 * d).sqrt());
        }
        points[steps].speed = 0.;
        for i in (0..steps).rev() {
            let d = length(sub(points[i].pos, points[i + 1].pos));
            points[i].speed = points[i]
                .speed
                .min((points[i + 1].speed.powi(2) + 2. * 9.0 * d).sqrt());
        }
        // Fit the whole schedule, with a top speed limit so a long straight
        // cannot absorb all the time lost in a succession of hairpins.
        const MAX_SPEED: f32 = 78.;
        for iteration in 0..=8 {
            for i in 1..=steps {
                let d = length(sub(points[i].pos, points[i - 1].pos));
                points[i].time =
                    points[i - 1].time + 2. * d / (points[i].speed + points[i - 1].speed).max(0.1);
            }
            let ratio = points[timed_steps].time / gold;
            if !ratio.is_finite() || ratio <= 0. {
                return None;
            }
            if (ratio - 1.).abs() < 0.00001 || iteration == 8 {
                break;
            }
            for p in &mut points {
                p.speed = (p.speed * ratio).min(MAX_SPEED);
            }
        }
        let j = points.partition_point(|p| p.progress < distance);
        let (a, b) = (&points[j - 1], &points[j]);
        let fraction = (distance - a.progress) / (b.progress - a.progress);
        let velocity = (a.speed.powi(2) + (b.speed.powi(2) - a.speed.powi(2)) * fraction)
            .max(0.)
            .sqrt();
        let crossing_time =
            a.time + 2. * length(sub(b.pos, a.pos)) * fraction / (a.speed + velocity).max(0.1);
        if !crossing_time.is_finite() || crossing_time <= 0.0 || crossing_time >= gold {
            return None;
        }
        Some(Self {
            points,
            start,
            crossing_time,
        })
    }

    pub(crate) fn advance(&self, rw: &Runway, car: &mut Racer, time: f32, dt: f32) {
        let pts = &self.points;
        let end = pts.len() - 1;
        let j = pts.partition_point(|p| p.time <= time).clamp(1, end);
        let a = &pts[j - 1];
        let b = &pts[j];
        let elapsed = (time - a.time).clamp(0., b.time - a.time);
        let fraction = elapsed / (b.time - a.time).max(0.0001);
        let speed = a.speed + (b.speed - a.speed) * fraction;
        let f = (fraction * (a.speed + speed) / (a.speed + b.speed).max(0.01)).clamp(0., 1.);
        let mut pos = add(a.pos, scale_v3(sub(b.pos, a.pos), f));
        let ta = normalize(sub(b.pos, pts[j.saturating_sub(2)].pos));
        let tb = normalize(sub(pts[(j + 1).min(end)].pos, a.pos));
        let direction = normalize(add(ta, scale_v3(sub(tb, ta), f)));
        let progress = a.progress + (b.progress - a.progress) * f;
        let state = &mut car.state;
        if let Some(h) = rw.sample_ground(pos[0], pos[2], pos[1]) {
            // A fence cap or curb can share a triangle footprint with the
            // road. Keep the vertical ride continuous across overlapping faces.
            let max_rise = 0.02 + speed * dt * 0.35;
            pos[1] = if dt > 0. {
                h.y.clamp(state.pos[1] - max_rise, state.pos[1] + max_rise)
            } else {
                h.y
            };
            state.ground_normal = h.normal;
            state.surface = h.surface;
        }
        let speed = if time > b.time { 0. } else { speed };
        let yaw = direction[0].atan2(direction[2]);
        let turn = (yaw - state.yaw).sin();
        state.yaw_rate = if dt > 0. { turn / dt } else { 0. };
        state.steer_angle =
            (-state.yaw_rate * car.specs.wheelbase / speed.max(4.)).clamp(-0.45, 0.45);
        state.yaw = yaw;
        state.vel = scale_v3(direction, speed);
        state.wheel_spin = (state.wheel_spin - speed * dt / car.specs.wheel_radius.max(0.1))
            .rem_euclid(std::f32::consts::TAU);
        state.pos = pos;
        state.speed_mps = speed;
        state.forward_speed = speed;
        state.braking = b.speed + 0.02 < a.speed && speed > 0.;
        state.brake_applied = if state.braking { 0.7 } else { 0. };
        state.brake_heat = (state.brake_heat + dt * (state.brake_applied - 0.25)).clamp(0., 1.);
        car.total_progress = progress;
        car.v_coord = (self.start + progress).rem_euclid(rw.track_length.max(1.));
        state.ribbon_v = car.v_coord;
        car.lap_time = time;
        car.total_time = time;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opengt4_formats::math::Aabb;

    #[test]
    fn rejoin_goes_around_a_barrier_and_keeps_timing_stations() {
        let mut rw = Runway::fallback_from_bounds(Aabb {
            min: [-100., 0., -100.],
            max: [100., 1., 100.],
        });
        rw.push_wall_segment([0., 6.], [0., -6.], 0., 0.);
        let mut points: Vec<_> = (0..=36)
            .map(|i| Point {
                pos: [i as f32 * 2.0 - 36., 0., 0.],
                progress: i as f32 * 2.,
                time: 0.,
                speed: 0.,
            })
            .collect();
        assert!(repair(&rw, &mut points));
        assert!(points[18].pos[2].abs() > 6.0);
        for pair in points.windows(2) {
            assert!(clear(&rw, pair[0].pos, pair[1].pos));
            assert_eq!(pair[1].progress - pair[0].progress, 2.);
        }
    }
}
