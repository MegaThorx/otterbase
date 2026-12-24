//! Finds a place for each table.
//!
//! Tables that hang together are put into columns, so that references go to
//! the left, and are sorted within them so that few lines cross. Each such
//! part is a block of its own, and the blocks are packed next to each other.
//! The same input always gives the same result.

use super::{Point, Rect, Size};

/// Between two tables of a column.
const BELOW: f32 = 28.;
/// Between two columns, with more room where many lines go through.
const BESIDE: f32 = 70.;
const MOST_BESIDE: f32 = 190.;
/// The room that a line gets on its way through a column.
const LANE: f32 = 12.;
const BETWEEN_BLOCKS: f32 = 70.;
/// How much wider than high the whole should be.
const SHAPE: f32 = 1.6;
const SWEEPS: usize = 16;

/// A place for each of these boxes. `links` go from the table with the key to
/// the one it refers to.
pub fn arrange(sizes: &[Size], links: &[(usize, usize)]) -> Vec<Point> {
    let mut spots = vec![Point::default(); sizes.len()];
    let links = tidy(links);
    let mut blocks = Vec::new();
    let mut alone = Vec::new();
    for part in parts(sizes.len(), &links) {
        match part.as_slice() {
            [one] => alone.push(*one),
            _ => blocks.push(block(&part, sizes, &links)),
        }
    }
    // The largest first, and the first table decides between equals.
    blocks.sort_by(|a, b| b.area().total_cmp(&a.area()));
    if !alone.is_empty() {
        blocks.push(rows(&alone, sizes));
    }
    let boxes: Vec<Size> = blocks.iter().map(|block| block.size).collect();
    for (block, corner) in blocks.iter().zip(pack(&boxes, BETWEEN_BLOCKS)) {
        for (ix, spot) in &block.spots {
            spots[*ix] = Point::new((corner.x + spot.x).round(), (corner.y + spot.y).round());
        }
    }
    spots
}

/// A place for the boxes that have none yet. The others stay where they are.
pub fn arrange_new(
    sizes: &[Size],
    links: &[(usize, usize)],
    known: &[Option<Point>],
) -> Vec<Point> {
    if known.iter().all(Option::is_none) {
        return arrange(sizes, links);
    }
    let links = tidy(links);
    let mut spots = known.to_vec();
    let mut boxes: Vec<Rect> = known
        .iter()
        .zip(sizes)
        .filter_map(|(spot, size)| Some(Rect::at((*spot)?, *size)))
        .collect();
    loop {
        // Whatever has the most neighbors with a place comes next.
        let next = (0..sizes.len())
            .filter(|ix| spots[*ix].is_none())
            .map(|ix| {
                let beside = |(a, b): &(usize, usize)| match ix {
                    ix if ix == *a => spots[*b].map(|spot| Rect::at(spot, sizes[*b])),
                    ix if ix == *b => spots[*a].map(|spot| Rect::at(spot, sizes[*a])),
                    _ => None,
                };
                (ix, links.iter().filter_map(beside).collect::<Vec<_>>())
            });
        let best = next.reduce(|best, other| match other.1.len() > best.1.len() {
            true => other,
            false => best,
        });
        let Some((ix, neighbors)) = best else {
            break;
        };
        let spot = free_spot(sizes[ix], &neighbors, &boxes);
        boxes.push(Rect::at(spot, sizes[ix]));
        spots[ix] = Some(spot);
    }
    spots.into_iter().map(Option::unwrap_or_default).collect()
}

/// The place closest to the neighbors that nothing else takes up.
fn free_spot(size: Size, neighbors: &[Rect], boxes: &[Rect]) -> Point {
    let Some(all) = Rect::around(boxes.iter().copied()) else {
        return Point::default();
    };
    let below = Point::new(all.x, (all.bottom() + BETWEEN_BLOCKS).round());
    if neighbors.is_empty() {
        // To the right of what is at the bottom already, as long as there is
        // room.
        let mut last = boxes
            .iter()
            .filter(|other| other.bottom() >= all.bottom() - 1.);
        let spot = last
            .next()
            .map(|last| Point::new(last.right() + BELOW, last.y));
        let fits = |spot: &Point| {
            let own = Rect::at(*spot, size);
            own.right() <= all.right() && is_free(&own, boxes)
        };
        return spot.filter(fits).unwrap_or(below);
    }
    // Along each side of every table nearby.
    let mut tried = Vec::new();
    let close = Rect::around(neighbors.iter().copied())
        .unwrap_or(all)
        .grown(700.);
    for other in boxes.iter().filter(|other| other.overlaps(&close)) {
        for x in [other.x - BESIDE - size.width, other.right() + BESIDE] {
            tried.extend([other.y, other.bottom() - size.height].map(|y| Point::new(x, y)));
        }
        for y in [other.y - BELOW - size.height, other.bottom() + BELOW] {
            tried.push(Point::new(other.x, y));
        }
    }
    let far = |spot: &Point| -> f32 {
        let middle = Rect::at(*spot, size).middle();
        let far = |other: &Rect| {
            let other = other.middle();
            (other.x - middle.x).abs() + (other.y - middle.y).abs() * 1.5
        };
        neighbors.iter().map(far).sum()
    };
    let free = tried
        .into_iter()
        .filter(|spot| is_free(&Rect::at(*spot, size), boxes));
    let best = free.min_by(|a, b| far(a).total_cmp(&far(b)));
    let best = best.unwrap_or(below);
    Point::new(best.x.round(), best.y.round())
}

fn is_free(own: &Rect, boxes: &[Rect]) -> bool {
    let own = own.grown(BELOW - 2.);
    !boxes.iter().any(|other| other.overlaps(&own))
}

/// Without those to the table itself, and each pair only once.
fn tidy(links: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut links: Vec<_> = links.iter().copied().filter(|(a, b)| a != b).collect();
    links.sort_unstable();
    links.dedup();
    links
}

/// The tables that hang together, each sorted, in the order of their first.
fn parts(count: usize, links: &[(usize, usize)]) -> Vec<Vec<usize>> {
    let mut leader: Vec<usize> = (0..count).collect();
    fn find(leader: &mut [usize], mut ix: usize) -> usize {
        while leader[ix] != ix {
            leader[ix] = leader[leader[ix]];
            ix = leader[ix];
        }
        ix
    }
    for (a, b) in links {
        let (a, b) = (find(&mut leader, *a), find(&mut leader, *b));
        // The smallest leads.
        leader[a.max(b)] = a.min(b);
    }
    let mut parts: Vec<Vec<usize>> = vec![Vec::new(); count];
    for ix in 0..count {
        let at = find(&mut leader, ix);
        parts[at].push(ix);
    }
    parts.retain(|part| !part.is_empty());
    parts
}

struct Block {
    size: Size,
    spots: Vec<(usize, Point)>,
}

impl Block {
    fn area(&self) -> f32 {
        self.size.width * self.size.height
    }
}

/// Tables without relations, in rows like the words of a text.
fn rows(tables: &[usize], sizes: &[Size]) -> Block {
    let own: Vec<Size> = tables.iter().map(|ix| sizes[*ix]).collect();
    let spots = pack(&own, BELOW);
    let boxes = spots
        .iter()
        .zip(&own)
        .map(|(spot, size)| Rect::at(*spot, *size));
    let all = Rect::around(boxes).unwrap_or_default();
    Block {
        size: Size {
            width: all.width,
            height: all.height,
        },
        spots: tables.iter().copied().zip(spots).collect(),
    }
}

/// Puts boxes next to each other until a row is full.
fn pack(boxes: &[Size], gap: f32) -> Vec<Point> {
    let area: f32 = boxes
        .iter()
        .map(|b| (b.width + gap) * (b.height + gap))
        .sum();
    let widest = boxes.iter().map(|b| b.width).fold(0., f32::max);
    let limit = (area * SHAPE).sqrt().max(widest);
    // Next to a high box, several rows of small ones fit.
    let mut spots = Vec::with_capacity(boxes.len());
    let (mut x, mut y, mut height) = (0f32, 0f32, 0f32);
    let mut shelf: Option<(f32, f32)> = None;
    for size in boxes {
        if x > 0. && x + size.width > limit {
            // Under the last box, if that leaves room.
            match shelf {
                Some((left, top))
                    if left + size.width <= limit && top + size.height <= y + height =>
                {
                    x = left;
                    spots.push(Point::new(x, top));
                    shelf = Some((left, top + size.height + gap));
                    x = limit;
                    continue;
                }
                _ => {
                    y += height + gap;
                    (x, height, shelf) = (0., 0., None);
                }
            }
        }
        spots.push(Point::new(x, y));
        if height > size.height + gap {
            shelf = Some((x, y + size.height + gap));
        }
        height = height.max(size.height);
        x += size.width + gap;
    }
    spots
}

/// A table, or the place where a line goes through a column.
#[derive(Clone, Copy)]
struct Node {
    /// `None` for a line.
    table: Option<usize>,
    height: f32,
    column: usize,
}

struct Columns {
    nodes: Vec<Node>,
    /// The nodes of each column, from top to bottom.
    order: Vec<Vec<usize>>,
    /// Neighbors in the column to the left, and to the right.
    left: Vec<Vec<usize>>,
    right: Vec<Vec<usize>>,
}

fn block(part: &[usize], sizes: &[Size], links: &[(usize, usize)]) -> Block {
    let own = |ix: usize| part.binary_search(&ix).ok();
    let links: Vec<(usize, usize)> = links
        .iter()
        .filter_map(|(a, b)| Some((own(*a)?, own(*b)?)))
        .collect();
    let sizes: Vec<Size> = part.iter().map(|ix| sizes[*ix]).collect();
    let mut rank = ranks(part.len(), &links);
    split(&mut rank, &sizes, &links);
    let mut columns = Columns::new(&rank, &sizes, &links);
    columns.untangle();
    let tops = columns.tops();

    let mut spots = Vec::with_capacity(part.len());
    let mut x = 0.;
    for (ix, column) in columns.order.iter().enumerate() {
        let tables = column.iter().filter_map(|node| {
            let table = columns.nodes[*node].table?;
            Some((table, tops[*node]))
        });
        let tables: Vec<(usize, f32)> = tables.collect();
        let widest = tables
            .iter()
            .map(|(table, _)| sizes[*table].width)
            .fold(0., f32::max);
        for (table, top) in tables {
            // In the middle, unless that is far from both sides.
            let inset = ((widest - sizes[table].width) / 2.).min(40.);
            spots.push((part[table], Point::new(x + inset, top)));
        }
        let lines: usize = column.iter().map(|node| columns.right[*node].len()).sum();
        let gap = (BESIDE + 5. * lines as f32).min(MOST_BESIDE);
        x += widest
            + if ix + 1 < columns.order.len() {
                gap
            } else {
                0.
            };
    }
    let top = spots
        .iter()
        .map(|(_, spot)| spot.y)
        .fold(f32::MAX, f32::min);
    spots.iter_mut().for_each(|(_, spot)| spot.y -= top);
    let bottom = spots.iter().map(|(ix, spot)| {
        let table = own(*ix).unwrap_or_default();
        spot.y + sizes[table].height
    });
    Block {
        size: Size {
            width: x,
            height: bottom.fold(0., f32::max),
        },
        spots,
    }
}

/// The column of each table: to the right of all that it refers to. Of tables
/// that refer to each other in a circle, one has to give way.
fn ranks(count: usize, links: &[(usize, usize)]) -> Vec<usize> {
    let mut to: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut from: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (a, b) in links {
        to[*a].push(*b);
    }
    // Links that close a circle are turned around.
    let mut state = vec![0u8; count];
    let mut done = Vec::with_capacity(count);
    let mut forward: Vec<Vec<usize>> = vec![Vec::new(); count];
    for start in 0..count {
        if state[start] != 0 {
            continue;
        }
        let mut stack = vec![(start, 0)];
        state[start] = 1;
        while let Some((node, next)) = stack.last_mut() {
            let node = *node;
            let Some(other) = to[node].get(*next).copied() else {
                state[node] = 2;
                done.push(node);
                stack.pop();
                continue;
            };
            *next += 1;
            match state[other] {
                1 => forward[other].push(node),
                0 => {
                    forward[node].push(other);
                    state[other] = 1;
                    stack.push((other, 0));
                }
                _ => forward[node].push(other),
            }
        }
    }
    for (node, others) in forward.iter().enumerate() {
        for other in others {
            from[*other].push(node);
        }
    }
    // What was turned around can come before what it refers to now, so this
    // takes an order of its own.
    let mut open: Vec<usize> = forward.iter().map(Vec::len).collect();
    let mut order: Vec<usize> = done.iter().copied().filter(|ix| open[*ix] == 0).collect();
    let mut rank = vec![0; count];
    let mut at = 0;
    while let Some(node) = order.get(at).copied() {
        at += 1;
        for other in &from[node] {
            rank[*other] = rank[*other].max(rank[node] + 1);
            open[*other] -= 1;
            if open[*other] == 0 {
                order.push(*other);
            }
        }
    }
    // Closer to what they belong to: a table that only others far to the right
    // refer to goes there.
    for _ in 0..4 {
        for node in order.iter().rev().copied() {
            let least = forward[node].iter().map(|other| rank[*other] + 1).max();
            let most = from[node].iter().map(|other| rank[*other] - 1).min();
            let (least, most) = (least.unwrap_or(0), most.unwrap_or(rank[node]));
            if least > most {
                continue;
            }
            let neighbors = forward[node].iter().chain(&from[node]);
            let mut near: Vec<usize> = neighbors.map(|other| rank[*other]).collect();
            near.sort_unstable();
            if let Some(middle) = near.get(near.len() / 2) {
                rank[node] = (*middle).clamp(least, most);
            }
        }
    }
    let first = rank.iter().copied().min().unwrap_or(0);
    rank.iter_mut().for_each(|rank| *rank -= first);
    rank
}

/// Makes several columns of one that would get much higher than the whole is
/// wide.
fn split(rank: &mut [usize], sizes: &[Size], links: &[(usize, usize)]) {
    let area = sizes
        .iter()
        .map(|s| (s.width + BESIDE) * (s.height + BELOW));
    let most = (area.sum::<f32>() / SHAPE).sqrt() * 1.15;
    let mut neighbors: Vec<Vec<usize>> = vec![Vec::new(); sizes.len()];
    for (a, b) in links {
        neighbors[*a].push(*b);
        neighbors[*b].push(*a);
    }
    let count = rank.iter().max().map_or(0, |last| last + 1);
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (ix, rank) in rank.iter().enumerate() {
        columns[*rank].push(ix);
    }
    let mut next = 0;
    for mut column in columns.into_iter().filter(|column| !column.is_empty()) {
        let height =
            |column: &[usize]| -> f32 { column.iter().map(|ix| sizes[*ix].height + BELOW).sum() };
        let pieces = (height(&column) / most).ceil().max(1.) as usize;
        if pieces > 1 {
            // Tables with the same neighbors stay together.
            column.sort_by_key(|ix| (neighbors[*ix].iter().min().copied(), *ix));
        }
        let share = height(&column) / pieces as f32;
        let mut filled = 0.;
        for ix in column {
            let piece = ((filled / share) as usize).min(pieces - 1);
            rank[ix] = next + piece;
            filled += sizes[ix].height + BELOW;
        }
        next += pieces;
    }
}

impl Columns {
    fn new(rank: &[usize], sizes: &[Size], links: &[(usize, usize)]) -> Self {
        let count = rank.iter().max().map_or(0, |last| last + 1);
        let tables = rank.iter().zip(sizes).enumerate();
        let mut nodes: Vec<Node> = tables
            .map(|(ix, (rank, size))| Node {
                table: Some(ix),
                height: size.height,
                column: *rank,
            })
            .collect();
        let (mut left, mut right) = (vec![Vec::new(); nodes.len()], vec![Vec::new(); nodes.len()]);
        for (a, b) in links {
            let (start, end) = match rank[*a] < rank[*b] {
                true => (*a, *b),
                false => (*b, *a),
            };
            let mut before = start;
            for column in rank[start] + 1..=rank[end] {
                let node = match column == rank[end] {
                    true => end,
                    false => {
                        nodes.push(Node {
                            table: None,
                            height: 0.,
                            column,
                        });
                        left.push(Vec::new());
                        right.push(Vec::new());
                        nodes.len() - 1
                    }
                };
                right[before].push(node);
                left[node].push(before);
                before = node;
            }
        }
        let mut order = vec![Vec::new(); count];
        for (ix, node) in nodes.iter().enumerate() {
            order[node.column].push(ix);
        }
        Self {
            nodes,
            order,
            left,
            right,
        }
    }

    /// Sorts each column by where its neighbors are, back and forth, and keeps
    /// the best of all orders.
    fn untangle(&mut self) {
        let mut best = (self.crossings(), self.order.clone());
        let mut place = vec![0f32; self.nodes.len()];
        for sweep in 0..SWEEPS {
            if best.0 == 0 {
                break;
            }
            let to_right = sweep % 2 == 0;
            let count = self.order.len();
            for column in &self.order {
                for (at, node) in column.iter().enumerate() {
                    place[*node] = (at as f32 + 0.5) / column.len() as f32;
                }
            }
            for step in 0..count {
                let column = if to_right { step } else { count - 1 - step };
                let near = if to_right { &self.left } else { &self.right };
                let mut keyed: Vec<(f32, usize)> = self.order[column]
                    .iter()
                    .map(|node| {
                        let others = &near[*node];
                        let sum: f32 = others.iter().map(|other| place[*other]).sum();
                        let key = match others.is_empty() {
                            true => place[*node],
                            false => sum / others.len() as f32,
                        };
                        (key, *node)
                    })
                    .collect();
                keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
                let length = keyed.len() as f32;
                for (at, (_, node)) in keyed.iter().enumerate() {
                    place[*node] = (at as f32 + 0.5) / length;
                }
                self.order[column] = keyed.into_iter().map(|(_, node)| node).collect();
            }
            let crossings = self.crossings();
            if crossings < best.0 {
                best = (crossings, self.order.clone());
            }
        }
        self.order = best.1;
    }

    fn crossings(&self) -> usize {
        let mut at = vec![0; self.nodes.len()];
        for column in &self.order {
            for (ix, node) in column.iter().enumerate() {
                at[*node] = ix;
            }
        }
        let mut total = 0;
        for pair in self.order.windows(2) {
            // Counts, for each line, those that started above it and end
            // below.
            let mut tree = vec![0usize; pair[1].len() + 1];
            let mut seen = 0;
            for node in &pair[0] {
                let mut ends: Vec<usize> = self.right[*node].iter().map(|n| at[*n]).collect();
                ends.sort_unstable();
                for end in &ends {
                    let (mut ix, mut above) = (end + 1, 0);
                    while ix > 0 {
                        above += tree[ix];
                        ix &= ix - 1;
                    }
                    total += seen - above;
                }
                for end in ends {
                    let mut ix = end + 1;
                    while ix < tree.len() {
                        tree[ix] += 1;
                        ix += ix.isolate_lowest_one();
                    }
                    seen += 1;
                }
            }
        }
        total
    }

    /// Moves everything as close to the height of its neighbors as the others
    /// of the column let it.
    fn tops(&self) -> Vec<f32> {
        let mut middle = vec![0f32; self.nodes.len()];
        for column in &self.order {
            let mut y = 0.;
            for (at, node) in column.iter().enumerate() {
                let height = self.nodes[*node].height;
                y += if at > 0 {
                    self.gap(column[at - 1], *node)
                } else {
                    0.
                };
                middle[*node] = y + height / 2.;
                y += height;
            }
            column.iter().for_each(|node| middle[*node] -= y / 2.);
        }
        for round in 0..SWEEPS {
            let count = self.order.len();
            for step in 0..count {
                let column = if round % 2 == 0 {
                    step
                } else {
                    count - 1 - step
                };
                let wanted = self.order[column].iter().map(|node| {
                    let near = match round {
                        // At last, both sides matter.
                        round if round + 4 >= SWEEPS => [&self.left[*node][..], &self.right[*node]],
                        round if round % 2 == 0 => [&self.left[*node][..], &[]],
                        _ => [&self.right[*node][..], &[]],
                    };
                    let near = near.concat();
                    match near.is_empty() {
                        true => (middle[*node], 0.05),
                        false => {
                            let sum: f32 = near.iter().map(|other| middle[*other]).sum();
                            (sum / near.len() as f32, near.len() as f32)
                        }
                    }
                });
                let wanted: Vec<(f32, f32)> = wanted.collect();
                self.settle(column, &wanted, &mut middle);
            }
        }
        let nodes = self.nodes.iter().zip(middle);
        nodes
            .map(|(node, middle)| middle - node.height / 2.)
            .collect()
    }

    fn gap(&self, above: usize, below: usize) -> f32 {
        match (self.nodes[above].table, self.nodes[below].table) {
            (Some(_), Some(_)) => BELOW,
            (None, None) => LANE,
            _ => BELOW * 0.7,
        }
    }

    /// The places closest to those wanted that keep the order and the gaps:
    /// whatever would overlap moves on together.
    fn settle(&self, column: usize, wanted: &[(f32, f32)], middle: &mut [f32]) {
        let column = &self.order[column];
        // How far each is from the first if all stand close together.
        let mut offsets = Vec::with_capacity(column.len());
        let mut offset = 0.;
        for (at, node) in column.iter().enumerate() {
            if at > 0 {
                let above = column[at - 1];
                let heights = self.nodes[above].height + self.nodes[*node].height;
                offset += heights / 2. + self.gap(above, *node);
            }
            offsets.push(offset);
        }
        // Weighted mean, weight, and how many.
        let mut groups: Vec<(f32, f32, usize)> = Vec::new();
        for ((wanted, weight), offset) in wanted.iter().zip(&offsets) {
            let mut group = (wanted - offset, *weight, 1);
            while let Some(last) = groups.last().filter(|last| last.0 > group.0) {
                let weight = last.1 + group.1;
                let mean = (last.0 * last.1 + group.0 * group.1) / weight;
                group = (mean, weight, last.2 + group.2);
                groups.pop();
            }
            groups.push(group);
        }
        let mut at = 0;
        for (mean, _, count) in groups {
            for _ in 0..count {
                middle[column[at]] = mean + offsets[at];
                at += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Size = Size {
        width: 180.,
        height: 120.,
    };

    fn overlaps(spots: &[Point], sizes: &[Size]) -> usize {
        let boxes: Vec<Rect> = spots
            .iter()
            .zip(sizes)
            .map(|(p, s)| Rect::at(*p, *s))
            .collect();
        let pairs = boxes.iter().enumerate().map(|(ix, a)| {
            let rest = boxes[ix + 1..].iter();
            rest.filter(|b| a.overlaps(b)).count()
        });
        pairs.sum()
    }

    /// Like a large real schema: most refer to one or two earlier tables, a
    /// few of which many refer to.
    pub fn large(count: usize) -> (Vec<Size>, Vec<(usize, usize)>) {
        let mut seed = 7u64;
        let mut random = |below: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % below.max(1)
        };
        let mut links = Vec::new();
        let mut sizes = Vec::new();
        for ix in 0..count {
            sizes.push(Size {
                width: 140. + random(120) as f32,
                height: 60. + 19. * random(14) as f32,
            });
            for _ in 0..[0, 1, 1, 2, 2, 3][random(6)] {
                let to = match random(3) {
                    0 => random(8.min(ix)),
                    _ => ix.saturating_sub(1 + random(25)),
                };
                links.push((ix, to));
            }
        }
        (sizes, links)
    }

    #[test]
    fn references_go_to_the_left() {
        // items > orders > customers, items > products
        let spots = arrange(&[SIZE; 4], &[(2, 1), (1, 0), (2, 3)]);
        assert!(spots[0].x < spots[1].x && spots[1].x < spots[2].x);
        assert!(spots[3].x < spots[2].x);
        assert_eq!(overlaps(&spots, &[SIZE; 4]), 0);
        // With a circle, too.
        let spots = arrange(&[SIZE; 3], &[(0, 1), (1, 2), (2, 0), (1, 1)]);
        assert_eq!(overlaps(&spots, &[SIZE; 3]), 0);
        assert!(arrange(&[], &[]).is_empty());
    }

    #[test]
    fn a_star_does_not_become_a_tower() {
        let count = 61;
        let links: Vec<_> = (1..count).map(|ix| (0, ix)).collect();
        let sizes = vec![SIZE; count];
        let spots = arrange(&sizes, &links);
        assert_eq!(overlaps(&spots, &sizes), 0);
        let boxes = spots.iter().map(|spot| Rect::at(*spot, SIZE));
        let all = Rect::around(boxes).unwrap();
        assert!(
            all.height < all.width * 2. && all.width < all.height * 4.,
            "{all:?}"
        );
    }

    #[test]
    fn untangles_what_can_be_untangled() {
        // Two chains that are given the wrong way round.
        let links = [(2, 1), (3, 0), (4, 3), (5, 2)];
        let rank = ranks(6, &links);
        let mut columns = Columns::new(&rank, &[SIZE; 6], &links);
        assert!(columns.crossings() > 0);
        columns.untangle();
        assert_eq!(columns.crossings(), 0);
    }

    #[test]
    fn five_hundred_tables_take_no_time() {
        let (sizes, links) = large(500);
        let started = std::time::Instant::now();
        let spots = arrange(&sizes, &links);
        let took = started.elapsed();
        assert_eq!(overlaps(&spots, &sizes), 0);
        assert_eq!(spots, arrange(&sizes, &links));
        // Without optimization, and with others at work.
        assert!(took.as_secs() < 3, "{took:?}");
    }

    #[test]
    fn a_new_table_moves_no_other() {
        let (mut sizes, mut links) = large(120);
        let before = arrange(&sizes, &links);
        sizes.push(SIZE);
        links.push((120, 3));
        sizes.push(SIZE);
        let mut known: Vec<_> = before.iter().copied().map(Some).collect();
        known.extend([None, None]);
        let after = arrange_new(&sizes, &links, &known);
        assert_eq!(after[..120], before[..]);
        assert_eq!(overlaps(&after, &sizes), 0);
        let far = Rect::at(after[120], SIZE).middle().x - Rect::at(after[3], sizes[3]).middle().x;
        assert!(far.abs() < 1500., "{far}");
    }
}
