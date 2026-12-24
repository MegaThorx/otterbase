//! Finds the way of each line: only straight across and up or down, around
//! the tables where that is possible, and apart from other lines.

use super::{Point, Rect};

/// How far a line goes straight out of a table. The sign for how many has to
/// fit there.
pub const STUB: f32 = 26.;
/// The distance to tables that a line goes around.
const PAST: f32 = 14.;
/// Between two lines next to each other.
const LANE: f32 = 4.;
/// How many lanes there are on each side of where a line wants to be.
const LANES: i32 = 3;
/// What it is worth not to go through a table, and to have a corner less.
const THROUGH: f32 = 3000.;
const CORNER: f32 = 30.;

/// Where a line touches a table: at the left or the right, at this height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct End {
    pub table: usize,
    pub y: f32,
}

/// The corners of each line, from its first to its second end. A quick answer
/// can go through tables where a better one takes some searching.
pub fn route(boxes: &[Rect], lines: &[(End, End)], is_quick: bool) -> Vec<Vec<Point>> {
    let grid = Grid::new(boxes);
    let mut ways: Vec<Vec<Point>> = lines
        .iter()
        .map(|(from, to)| way(boxes, &grid, *from, *to, is_quick))
        .collect();
    let target = |ix: usize| (lines[ix].1.table, lines[ix].1.y.to_bits());
    spread(&mut ways, target, true);
    spread(&mut ways, target, false);
    ways.iter_mut().for_each(simplify);
    ways
}

fn way(boxes: &[Rect], grid: &Grid, from: End, to: End, is_quick: bool) -> Vec<Point> {
    let (Some(a), Some(b)) = (boxes.get(from.table), boxes.get(to.table)) else {
        return Vec::new();
    };
    if from.table == to.table {
        let x = a.right();
        // One that refers to itself needs some height to be seen.
        let end = match (from.y - to.y).abs() < 14. {
            true => (from.y + 16.).min(a.bottom() + 12.),
            false => to.y,
        };
        return vec![
            Point::new(x, from.y),
            Point::new(x + STUB, from.y),
            Point::new(x + STUB, end),
            Point::new(x, end),
        ];
    }
    let own = [from.table, to.table];
    let cost = |way: &[Point]| {
        let mut cost = CORNER * way.len() as f32;
        for pair in way.windows(2) {
            cost += (pair[0].x - pair[1].x).abs() + (pair[0].y - pair[1].y).abs();
            cost += THROUGH * grid.hits(boxes, pair[0], pair[1], own) as f32;
        }
        cost
    };
    let mut best: (f32, Vec<Point>) = (f32::MAX, Vec::new());
    let mut consider = |way: Vec<Point>| {
        let cost = cost(&way);
        if cost < best.0 {
            best = (cost, way);
        }
    };
    let sides = |rect: &Rect, y: f32| {
        [
            (Point::new(rect.x, y), rect.x - STUB),
            (Point::new(rect.right(), y), rect.right() + STUB),
        ]
    };
    let mut pairs = Vec::with_capacity(4);
    for (start, out) in sides(a, from.y) {
        for (end, back) in sides(b, to.y) {
            let (goes_right, comes_left) = (out > start.x, back < end.x);
            pairs.push((start, out, end, back));
            let mut middles = Vec::with_capacity(5);
            match (goes_right, comes_left) {
                (true, true) if out <= back => middles.extend([0.5, 0., 1., 0.25, 0.75]),
                (false, false) if out >= back => middles.extend([0.5, 0., 1., 0.25, 0.75]),
                (true, false) => middles.push(if out > back { 0. } else { 1. }),
                (false, true) => middles.push(if out < back { 0. } else { 1. }),
                // It would have to go back through the table.
                _ => continue,
            }
            for share in middles {
                let x = out + (back - out) * share;
                consider(vec![
                    start,
                    Point::new(x, start.y),
                    Point::new(x, end.y),
                    end,
                ]);
            }
        }
    }
    if is_quick || best.0 < THROUGH {
        return best.1;
    }
    // Not over the whole drawing: a line that goes far out of its way is no
    // easier to follow than one that is hidden for a bit.
    let near = Rect::around([*a, *b]).unwrap_or(*a).grown(350.);
    let maze = Maze::new(boxes, grid, near, own, [from.y, to.y]);
    for (start, out, end, back) in pairs {
        let way = maze.way(Point::new(out, start.y), Point::new(back, end.y));
        let Some(mut way) = way else {
            continue;
        };
        way.insert(0, start);
        way.push(end);
        simplify(&mut way);
        let cost = cost(&way);
        if cost < best.0 {
            best = (cost, way);
        }
    }
    best.1
}

/// The ways between the tables of a part of the drawing, along their edges.
struct Maze {
    xs: Vec<f32>,
    ys: Vec<f32>,
    /// Whether one can go on to the right, and down, from each crossing.
    right: Vec<bool>,
    down: Vec<bool>,
}

/// Of each direction, at most so many ways.
const WAYS: usize = 60;

impl Maze {
    fn new(boxes: &[Rect], grid: &Grid, near: Rect, own: [usize; 2], heights: [f32; 2]) -> Self {
        let found = grid.within(boxes, near);
        let mut xs = Vec::new();
        let mut ys = heights.to_vec();
        for ix in &found {
            let rect = boxes[*ix].grown(PAST);
            xs.extend([rect.x, rect.right()]);
            ys.extend([rect.y, rect.bottom()]);
        }
        for ix in own {
            xs.extend([boxes[ix].x - STUB, boxes[ix].right() + STUB]);
        }
        let middle = near.middle();
        let tidy = |mut all: Vec<f32>, middle: f32, keep: &dyn Fn(f32) -> bool| {
            all.sort_by(f32::total_cmp);
            all.dedup();
            all.sort_by(|a, b| {
                let far = |at: f32| (!keep(at), (at - middle).abs());
                let (a, b) = (far(*a), far(*b));
                a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
            });
            all.truncate(WAYS);
            all.sort_by(f32::total_cmp);
            all
        };
        let is_end = |x: f32| {
            let mut own = own.iter().map(|ix| boxes[*ix]);
            own.any(|rect| x == rect.x - STUB || x == rect.right() + STUB)
        };
        let xs = tidy(xs, middle.x, &is_end);
        let ys = tidy(ys, middle.y, &|y| heights.contains(&y));
        let mut maze = Self {
            right: vec![true; xs.len() * ys.len()],
            down: vec![true; xs.len() * ys.len()],
            xs,
            ys,
        };
        for ix in found {
            maze.block(boxes[ix].grown(5.));
        }
        maze
    }

    fn block(&mut self, rect: Rect) {
        let inside = |all: &[f32], from: f32, to: f32| {
            all.partition_point(|at| *at <= from)..all.partition_point(|at| *at < to)
        };
        let across = inside(&self.xs, rect.x, rect.right());
        let down = inside(&self.ys, rect.y, rect.bottom());
        let width = self.xs.len();
        for y in down.clone() {
            // Also from the last way before it.
            for x in across.start.saturating_sub(1)..across.end.max(across.start) {
                self.right[y * width + x] = false;
            }
        }
        for x in across {
            for y in down.start.saturating_sub(1)..down.end.max(down.start) {
                self.down[y * width + x] = false;
            }
        }
    }

    fn way(&self, from: Point, to: Point) -> Option<Vec<Point>> {
        let find = |all: &[f32], at: f32| all.iter().position(|other| *other == at);
        let (width, count) = (self.xs.len(), self.xs.len() * self.ys.len());
        let start = find(&self.ys, from.y)? * width + find(&self.xs, from.x)?;
        let goal = find(&self.ys, to.y)? * width + find(&self.xs, to.x)?;
        // Each crossing twice: reached from the side, and from above or below.
        let mut cost = vec![f32::MAX; count * 2];
        let mut before = vec![usize::MAX; count * 2];
        let mut open = std::collections::BinaryHeap::new();
        cost[start] = 0.;
        open.push(Next(0., start));
        while let Some(Next(far, state)) = open.pop() {
            let (at, is_upright) = (state % count, state >= count);
            if far > cost[state] {
                continue;
            }
            if at == goal {
                let mut way = Vec::new();
                let mut state = state;
                while state != usize::MAX {
                    let at = state % count;
                    way.push(Point::new(self.xs[at % width], self.ys[at / width]));
                    state = before[state];
                }
                way.reverse();
                return Some(way);
            }
            let (x, y) = (at % width, at / width);
            let mut go = |other: usize, upright: bool, length: f32| {
                let corner = if upright == is_upright { 0. } else { CORNER };
                // The line arrives from the side.
                let last = if other == goal && upright { CORNER } else { 0. };
                let state = other + if upright { count } else { 0 };
                let far = far + length + corner + last;
                if far < cost[state] {
                    (cost[state], before[state]) = (far, at + if is_upright { count } else { 0 });
                    open.push(Next(far, state));
                }
            };
            if x + 1 < width && self.right[at] {
                go(at + 1, false, self.xs[x + 1] - self.xs[x]);
            }
            if x > 0 && self.right[at - 1] {
                go(at - 1, false, self.xs[x] - self.xs[x - 1]);
            }
            if y + 1 < self.ys.len() && self.down[at] {
                go(at + width, true, self.ys[y + 1] - self.ys[y]);
            }
            if y > 0 && self.down[at - width] {
                go(at - width, true, self.ys[y] - self.ys[y - 1]);
            }
        }
        None
    }
}

/// The closest comes first.
struct Next(f32, usize);

impl PartialEq for Next {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Next {}

impl PartialOrd for Next {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Next {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.0.total_cmp(&self.0).then(other.1.cmp(&self.1))
    }
}

/// Moves lines apart that would lie on top of each other. Those that end at
/// the same place may stay together.
fn spread(ways: &mut [Vec<Point>], target: impl Fn(usize) -> (usize, u32), upright: bool) {
    struct Part {
        way: usize,
        /// The first of its two corners.
        at: usize,
        /// Where it is on the axis that it can be moved on.
        place: f32,
        from: f32,
        to: f32,
    }
    let mut parts = Vec::new();
    for (ix, way) in ways.iter().enumerate() {
        // The first and last part are bound to the tables.
        for at in 1..way.len().saturating_sub(2) {
            let (a, b) = (way[at], way[at + 1]);
            let (place, other, from, to) = match upright {
                true => (a.x, b.x, a.y, b.y),
                false => (a.y, b.y, a.x, b.x),
            };
            if place == other && from != to {
                parts.push(Part {
                    way: ix,
                    at,
                    place,
                    from: from.min(to),
                    to: from.max(to),
                });
            }
        }
    }
    parts.sort_by(|a, b| a.place.total_cmp(&b.place).then(a.from.total_cmp(&b.from)));
    let mut rest = parts.as_slice();
    while let Some(first) = rest.first() {
        let mut count = 1;
        let mut last = first.place;
        while rest.get(count).is_some_and(|next| next.place - last < LANE) {
            last = rest[count].place;
            count += 1;
        }
        let (group, others) = rest.split_at(count);
        rest = others;
        if count == 1 {
            continue;
        }
        let mut group: Vec<&Part> = group.iter().collect();
        group.sort_by(|a, b| a.from.total_cmp(&b.from).then(a.way.cmp(&b.way)));
        // In each lane, what is in it: up to where, and to which end it goes.
        let mut lanes: Vec<Vec<(f32, (usize, u32))>> = Vec::new();
        for part in group {
            let target = target(part.way);
            let fits = |lane: &Vec<(f32, (usize, u32))>| {
                let mut lane = lane.iter();
                lane.all(|(end, other)| *end + 1. < part.from || *other == target)
            };
            let lane = match lanes.iter().position(fits) {
                Some(lane) => lane,
                None => {
                    lanes.push(Vec::new());
                    lanes.len() - 1
                }
            };
            lanes[lane].retain(|(end, _)| *end + 1. >= part.from);
            lanes[lane].push((part.to, target));
            // In the middle, then on both sides of it.
            let lane = (lane as i32) % (2 * LANES + 1);
            let step = (lane + 1) / 2 * if lane % 2 == 0 { 1 } else { -1 };
            let place = first.place + step as f32 * LANE;
            for corner in [part.at, part.at + 1] {
                match upright {
                    true => ways[part.way][corner].x = place,
                    false => ways[part.way][corner].y = place,
                }
            }
        }
    }
}

/// Without corners where nothing turns.
fn simplify(way: &mut Vec<Point>) {
    way.dedup();
    let mut at = 1;
    while at + 1 < way.len() {
        let (a, b, c) = (way[at - 1], way[at], way[at + 1]);
        match (a.x == b.x && b.x == c.x) || (a.y == b.y && b.y == c.y) {
            true => drop(way.remove(at)),
            false => at += 1,
        }
    }
}

/// Finds the tables at a place without looking at all of them.
struct Grid {
    cells: Vec<Vec<usize>>,
    all: Rect,
    cell: (f32, f32),
    across: usize,
    down: usize,
}

impl Grid {
    fn new(boxes: &[Rect]) -> Self {
        let all = Rect::around(boxes.iter().copied())
            .unwrap_or_default()
            .grown(1.);
        let count = |size: f32| ((size / 250.) as usize).clamp(1, 100);
        let (across, down) = (count(all.width), count(all.height));
        let mut grid = Self {
            cells: vec![Vec::new(); across * down],
            cell: (all.width / across as f32, all.height / down as f32),
            all,
            across,
            down,
        };
        for (ix, rect) in boxes.iter().enumerate() {
            for cell in grid.cells_of(rect.grown(PAST)) {
                grid.cells[cell].push(ix);
            }
        }
        grid
    }

    fn cells_of(&self, rect: Rect) -> impl Iterator<Item = usize> + use<> {
        let place = |at: f32, start: f32, size: f32, count: usize| {
            (((at - start) / size).max(0.) as usize).min(count - 1)
        };
        let (left, right) = (
            place(rect.x, self.all.x, self.cell.0, self.across),
            place(rect.right(), self.all.x, self.cell.0, self.across),
        );
        let (top, bottom) = (
            place(rect.y, self.all.y, self.cell.1, self.down),
            place(rect.bottom(), self.all.y, self.cell.1, self.down),
        );
        let across = self.across;
        (top..=bottom).flat_map(move |y| (left..=right).map(move |x| y * across + x))
    }

    fn within(&self, boxes: &[Rect], area: Rect) -> Vec<usize> {
        let cells = self.cells_of(area).flat_map(|cell| &self.cells[cell]);
        let mut found: Vec<usize> = cells.copied().collect();
        found.sort_unstable();
        found.dedup();
        found.retain(|ix| boxes[*ix].overlaps(&area));
        found
    }

    /// How many tables a straight line goes through, or gets too close to.
    fn hits(&self, boxes: &[Rect], from: Point, to: Point, own: [usize; 2]) -> usize {
        let line = Rect::between(from, to);
        // A line has no width, and its own tables may be touched.
        let line = line.grown(0.1);
        let mut found: Vec<usize> = Vec::new();
        for cell in self.cells_of(line) {
            for ix in &self.cells[cell] {
                let margin = if own.contains(ix) { -2. } else { 5. };
                if boxes[*ix].grown(margin).overlaps(&line) && !found.contains(ix) {
                    found.push(*ix);
                }
            }
        }
        found.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(table: usize, y: f32) -> End {
        End { table, y }
    }

    fn is_straight(way: &[Point]) -> bool {
        way.windows(2)
            .all(|pair| pair[0].x == pair[1].x || pair[0].y == pair[1].y)
    }

    #[test]
    fn goes_around_what_is_in_the_way() {
        let boxes = [
            Rect::new(0., 0., 100., 100.),
            Rect::new(200., -50., 100., 200.),
            Rect::new(400., 0., 100., 100.),
        ];
        let ways = route(&boxes, &[(end(2, 50.), end(0, 50.))], false);
        let way = &ways[0];
        assert!(is_straight(way));
        assert_eq!(
            (way[0], way[way.len() - 1]),
            (Point::new(400., 50.), Point::new(100., 50.))
        );
        for pair in way.windows(2) {
            assert!(
                !Rect::between(pair[0], pair[1]).overlaps(&boxes[1]),
                "{way:?}"
            );
        }
        // Nothing in the way, and the same height: no corner at all.
        let ways = route(&boxes[..2], &[(end(1, 50.), end(0, 50.))], false);
        assert_eq!(ways[0].len(), 2);
    }

    #[test]
    fn tables_above_each_other_are_joined_at_the_side() {
        let boxes = [
            Rect::new(0., 0., 100., 100.),
            Rect::new(10., 200., 100., 100.),
        ];
        let way = &route(&boxes, &[(end(1, 250.), end(0, 50.))], false)[0];
        assert!(is_straight(way));
        let side = way[1].x;
        assert!(!(0. ..=110.).contains(&side), "{way:?}");
        let own = &route(&boxes, &[(end(0, 50.), end(0, 20.))], false)[0];
        assert_eq!(own.len(), 4);
    }

    #[test]
    fn lines_do_not_hide_each_other() {
        let boxes = [
            Rect::new(0., 0., 100., 400.),
            Rect::new(300., 0., 100., 400.),
        ];
        let lines = [
            (end(1, 50.), end(0, 300.)),
            (end(1, 100.), end(0, 350.)),
            (end(1, 150.), end(0, 350.)),
        ];
        let ways = route(&boxes, &lines, false);
        assert_ne!(ways[0][1].x, ways[1][1].x);
        // These two end at the same place.
        assert_eq!(ways[1][1].x, ways[2][1].x);
    }
}
