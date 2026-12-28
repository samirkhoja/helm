//! Places a view's boxes and arrows.
//!
//! Boxes go in rows, each arrow pointing down where it can, with at most
//! `columns` boxes to a row so a level fits the rail. Arrows that pass a row
//! get a lane through it, so they never cross a box, and those on their way to
//! the same box share one: a part that everything uses is one line coming in,
//! not ten. The same view always comes out the same.

use std::collections::VecDeque;

use super::View;

/// A box's size, and the space around it.
pub const NODE_WIDTH: f32 = 140.;
pub const NODE_HEIGHT: f32 = 46.;
const COLUMN_GAP: f32 = 20.;
const ROW_GAP: f32 = 54.;
/// Room between two lanes, and between a lane and a box.
const LANE_GAP: f32 = 10.;
const LANE_MARGIN: f32 = 14.;
/// How much of a box's edge arrows spread over.
const PORT_SPREAD: f32 = 0.6;

const LABEL_HEIGHT: f32 = 16.;
/// The most of a caption an arrow shows, in characters.
pub const LABEL_CHARS: usize = 22;
/// How wide a character of a caption is taken to be.
const LABEL_CHAR_WIDTH: f32 = 5.6;

pub type Point = (f32, f32);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn center(&self) -> Point {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }

    /// The smallest rectangle around both.
    pub fn union(&self, other: &Rect) -> Rect {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Rect {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }

    pub fn contains(&self, (x, y): Point) -> bool {
        (self.x..=self.x + self.width).contains(&x) && (self.y..=self.y + self.height).contains(&y)
    }

    pub fn overlaps(&self, other: &Rect) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

/// Where everything goes, in points at 100%, from the top left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// One for each of the view's nodes.
    pub nodes: Vec<Rect>,
    /// One for each of the view's edges.
    pub edges: Vec<Route>,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route {
    /// From the start of the arrow to its point; see [`curves`].
    pub points: Vec<Point>,
    /// Where its caption goes, if there's room for it.
    pub label: Option<Rect>,
}

/// A cubic curve: start, two control points, end.
pub type Curve = (Point, Point, Point, Point);

/// The curves that draw a route. Each leaves and arrives straight up or
/// down, so it stays between the rows it joins.
pub fn curves(points: &[Point]) -> impl Iterator<Item = Curve> + '_ {
    points.windows(2).map(|pair| {
        let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
        let middle = (ay + by) / 2.;
        ((ax, ay), (ax, middle), (bx, middle), (bx, by))
    })
}

/// A point along a curve, `t` from 0 to 1.
pub fn along((a, b, c, d): Curve, t: f32) -> Point {
    let u = 1. - t;
    let mix = |a: f32, b: f32, c: f32, d: f32| {
        u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d
    };
    (mix(a.0, b.0, c.0, d.0), mix(a.1, b.1, c.1, d.1))
}

/// A point along a whole route, `t` from 0 to 1, at about an even pace.
pub fn along_route(points: &[Point], t: f32) -> Point {
    let curves: Vec<Curve> = curves(points).collect();
    let length = |(a, _, _, d): &Curve| (a.0 - d.0).hypot(a.1 - d.1).max(0.01);
    let mut left = t.clamp(0., 1.) * curves.iter().map(length).sum::<f32>();
    for curve in &curves {
        let length = length(curve);
        if left <= length {
            return along(*curve, left / length);
        }
        left -= length;
    }
    points.last().copied().unwrap_or_default()
}

/// What takes up room in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Node(usize),
    /// Trunk `.0` passing through.
    Lane(usize),
}

impl Slot {
    fn width(self) -> f32 {
        match self {
            Slot::Node(_) => NODE_WIDTH,
            Slot::Lane(_) => 0.,
        }
    }

    /// The space before `next`.
    fn gap(self, next: Slot) -> f32 {
        match (self, next) {
            (Slot::Node(_), Slot::Node(_)) => COLUMN_GAP,
            (Slot::Lane(_), Slot::Lane(_)) => LANE_GAP,
            _ => LANE_MARGIN,
        }
    }
}

/// Where each of a row's slots starts, and how wide the row is.
fn spans(row: &[Slot]) -> (Vec<f32>, f32) {
    let mut starts = Vec::with_capacity(row.len());
    let mut x = 0.;
    for (index, slot) in row.iter().enumerate() {
        if index > 0 {
            x += row[index - 1].gap(*slot);
        }
        starts.push(x);
        x += slot.width();
    }
    (starts, x)
}

/// An edge as it's placed: its upper and lower ends, and the trunk it's part
/// of. Edges going to the same box, in the same direction, share a trunk.
#[derive(Clone, Copy)]
struct Down {
    upper: usize,
    lower: usize,
    trunk: usize,
}

pub fn layout(view: &View, columns: usize) -> Layout {
    let count = view.nodes.len();
    if count == 0 {
        return Layout::default();
    }
    let columns = columns.max(1);
    let down = downward(view);
    let mut rows = rows(view, &down, columns);
    let mut row_of = vec![0; count];
    for (row, slots) in rows.iter().enumerate() {
        for slot in slots {
            if let Slot::Node(node) = slot {
                row_of[*node] = row;
            }
        }
    }
    for edge in &down {
        for row in &mut rows[row_of[edge.upper] + 1..row_of[edge.lower]] {
            let lane = Slot::Lane(edge.trunk);
            if !row.contains(&lane) {
                row.push(lane);
            }
        }
    }
    order(&mut rows, &down);

    // Place each row, centred on the widest.
    let placed: Vec<(Vec<f32>, f32)> = rows.iter().map(|row| spans(row)).collect();
    let width = placed.iter().map(|(_, width)| *width).fold(0., f32::max);
    let mut nodes = vec![Rect::default(); count];
    // Where each trunk goes through each row.
    let mut lanes: Vec<Vec<(usize, f32)>> = vec![Vec::new(); down.len()];
    for (index, (row, (starts, across))) in rows.iter().zip(&placed).enumerate() {
        for (slot, start) in row.iter().zip(starts) {
            let x = start + (width - across) / 2.;
            match slot {
                Slot::Node(node) => {
                    nodes[*node] = Rect {
                        x,
                        y: index as f32 * (NODE_HEIGHT + ROW_GAP),
                        width: NODE_WIDTH,
                        height: NODE_HEIGHT,
                    }
                }
                Slot::Lane(trunk) => lanes[*trunk].push((index, x)),
            }
        }
    }
    let height = rows.len() as f32 * (NODE_HEIGHT + ROW_GAP) - ROW_GAP;
    // An edge takes its trunk's lanes from the row below where it starts.
    let lanes: Vec<Vec<(usize, f32)>> = down
        .iter()
        .map(|edge| {
            lanes[edge.trunk]
                .iter()
                .filter(|(row, _)| *row > row_of[edge.upper] && *row < row_of[edge.lower])
                .copied()
                .collect()
        })
        .collect();

    let mut edges = routes(view, &down, &nodes, &lanes);
    place_labels(view, &nodes, &mut edges, width);
    Layout {
        nodes,
        edges,
        width,
        height,
    }
}

/// Each edge with its upper end first: as given, except that enough of them
/// are turned around to leave no way to go in a circle.
fn downward(view: &View) -> Vec<Down> {
    #[derive(Clone, Copy, PartialEq)]
    enum Seen {
        No,
        Open,
        Done,
    }
    fn visit(at: usize, view: &View, seen: &mut [Seen], turned: &mut [bool]) {
        seen[at] = Seen::Open;
        for (index, edge) in view.edges.iter().enumerate() {
            if edge.from != at {
                continue;
            }
            match seen[edge.to] {
                Seen::Open => turned[index] = true,
                Seen::No => visit(edge.to, view, seen, turned),
                Seen::Done => {}
            }
        }
        seen[at] = Seen::Done;
    }
    let mut seen = vec![Seen::No; view.nodes.len()];
    let mut turned = vec![false; view.edges.len()];
    let arrows_in = |node: usize| view.edges.iter().filter(|edge| edge.to == node).count();
    // From where nothing leads first, so arrows mostly keep their direction.
    let mut starts: Vec<usize> = (0..view.nodes.len()).collect();
    starts.sort_by_key(|&node| (arrows_in(node), node));
    for node in starts {
        if seen[node] == Seen::No {
            visit(node, view, &mut seen, &mut turned);
        }
    }
    let mut trunks: Vec<(usize, bool)> = Vec::new();
    view.edges
        .iter()
        .zip(turned)
        .map(|(edge, turned)| {
            let (upper, lower) = if turned {
                (edge.to, edge.from)
            } else {
                (edge.from, edge.to)
            };
            let trunk = trunks
                .iter()
                .position(|known| *known == (lower, turned))
                .unwrap_or_else(|| {
                    trunks.push((lower, turned));
                    trunks.len() - 1
                });
            Down {
                upper,
                lower,
                trunk,
            }
        })
        .collect()
}

/// Puts each node below everything that points at it, then breaks rows that
/// are too long. Nodes nothing connects go last.
fn rows(view: &View, down: &[Down], columns: usize) -> Vec<Vec<Slot>> {
    let count = view.nodes.len();
    let mut waiting = vec![0; count];
    for edge in down {
        waiting[edge.lower] += 1;
    }
    let mut depth = vec![0; count];
    let mut ready: VecDeque<usize> = (0..count).filter(|&node| waiting[node] == 0).collect();
    while let Some(node) = ready.pop_front() {
        for edge in down.iter().filter(|edge| edge.upper == node) {
            let below = edge.lower;
            depth[below] = depth[below].max(depth[node] + 1);
            waiting[below] -= 1;
            if waiting[below] == 0 {
                ready.push_back(below);
            }
        }
    }
    let connected = |node: usize| {
        down.iter()
            .any(|edge| edge.upper == node || edge.lower == node)
    };
    let deepest = depth.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); deepest + 2];
    for (node, &depth) in depth.iter().enumerate() {
        let layer = if connected(node) { depth } else { deepest + 1 };
        layers[layer].push(node);
    }
    // Order by what's above before breaking, so neighbours stay together.
    let mut place = vec![0f32; count];
    let mut rows = Vec::new();
    for mut layer in layers {
        let above = |node: usize| {
            average(
                down.iter()
                    .filter(|edge| edge.lower == node)
                    .map(|edge| place[edge.upper]),
            )
        };
        let mut keyed: Vec<(f32, usize)> = layer
            .drain(..)
            .map(|node| (above(node).unwrap_or(node as f32), node))
            .collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (index, (_, node)) in keyed.iter().enumerate() {
            place[*node] = index as f32;
        }
        for row in keyed.chunks(columns) {
            rows.push(row.iter().map(|(_, node)| Slot::Node(*node)).collect());
        }
    }
    rows
}

fn average(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0., 0), |(sum, count), value| (sum + value, count + 1));
    (count > 0).then(|| sum / count as f32)
}

/// Sorts each row by where its neighbours are, down and up a few times, so
/// fewer arrows cross.
fn order(rows: &mut [Vec<Slot>], down: &[Down]) {
    let joined = |a: Slot, b: Slot| match (a, b) {
        (Slot::Lane(a), Slot::Lane(b)) => a == b,
        (Slot::Lane(trunk), Slot::Node(node)) | (Slot::Node(node), Slot::Lane(trunk)) => down
            .iter()
            .any(|edge| edge.trunk == trunk && (edge.upper == node || edge.lower == node)),
        (Slot::Node(a), Slot::Node(b)) => down
            .iter()
            .any(|edge| (edge.upper, edge.lower) == (a, b) || (edge.upper, edge.lower) == (b, a)),
    };
    // A slot's middle, from the middle of its row.
    let middles = |row: &[Slot]| -> Vec<f32> {
        let (starts, width) = spans(row);
        row.iter()
            .zip(starts)
            .map(|(slot, start)| start + slot.width() / 2. - width / 2.)
            .collect()
    };
    let settle = |rows: &mut [Vec<Slot>], row: usize, near: usize| {
        let there = middles(&rows[near]);
        let here = middles(&rows[row]);
        let mut keyed: Vec<(f32, usize, Slot)> = rows[row]
            .iter()
            .enumerate()
            .map(|(index, &slot)| {
                let pull = average(
                    rows[near]
                        .iter()
                        .zip(&there)
                        .filter(|(other, _)| joined(slot, **other))
                        .map(|(_, at)| *at),
                );
                (pull.unwrap_or(here[index]), index, slot)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        rows[row] = keyed.into_iter().map(|(_, _, slot)| slot).collect();
    };
    for _ in 0..4 {
        for row in 1..rows.len() {
            settle(rows, row, row - 1);
        }
        for row in (0..rows.len().saturating_sub(1)).rev() {
            settle(rows, row, row + 1);
        }
    }
}

/// Each edge's points, from its start to its arrowhead.
fn routes(view: &View, down: &[Down], nodes: &[Rect], lanes: &[Vec<(usize, f32)>]) -> Vec<Route> {
    // Arrows share a box's edge in the order of where they're going. A trunk
    // comes in at one place.
    let mut below: Vec<Vec<(f32, usize)>> = vec![Vec::new(); nodes.len()];
    let mut above: Vec<Vec<(f32, usize)>> = vec![Vec::new(); nodes.len()];
    for (index, edge) in down.iter().enumerate() {
        let first = lanes[index].first().map(|lane| lane.1);
        let last = lanes[index].last().map(|lane| lane.1);
        below[edge.upper].push((first.unwrap_or(nodes[edge.lower].center().0), index));
        let from = last.unwrap_or(nodes[edge.upper].center().0);
        let ports = &mut above[edge.lower];
        match ports.iter_mut().find(|(_, trunk)| *trunk == edge.trunk) {
            Some((at, _)) => *at = (*at + from) / 2.,
            None => ports.push((from, edge.trunk)),
        }
    }
    let port = |ports: &mut Vec<(f32, usize)>, rect: Rect, key: usize| {
        ports.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let at = ports.iter().position(|port| port.1 == key).unwrap_or(0);
        let share = (at as f32 + 0.5) / ports.len().max(1) as f32 - 0.5;
        rect.center().0 + share * rect.width * PORT_SPREAD
    };
    down.iter()
        .enumerate()
        .map(|(index, edge)| {
            let (top, bottom) = (nodes[edge.upper], nodes[edge.lower]);
            let mut points = vec![(port(&mut below[edge.upper], top, index), top.y + top.height)];
            for &(row, x) in &lanes[index] {
                let y = row as f32 * (NODE_HEIGHT + ROW_GAP);
                points.push((x, y));
                points.push((x, y + NODE_HEIGHT));
            }
            points.push((port(&mut above[edge.lower], bottom, edge.trunk), bottom.y));
            if view.edges[index].from != edge.upper {
                points.reverse();
            }
            Route {
                points,
                label: None,
            }
        })
        .collect()
}

/// Finds each caption a spot on its arrow, clear of the boxes and of the
/// captions placed before it, and of other arrows if it can be.
fn place_labels(view: &View, nodes: &[Rect], routes: &mut [Route], width: f32) {
    // Points along every arrow, close enough together that none slips past
    // a caption.
    let drawn: Vec<Vec<Point>> = routes
        .iter()
        .map(|route| {
            curves(&route.points)
                .flat_map(|curve| (0..=16).map(move |t| along(curve, t as f32 / 16.)))
                .collect()
        })
        .collect();
    let mut taken: Vec<Rect> = nodes.to_vec();
    for (index, (edge, route)) in view.edges.iter().zip(routes).enumerate() {
        let chars = edge.caption().chars().count().min(LABEL_CHARS);
        if chars == 0 {
            continue;
        }
        let label_width = chars as f32 * LABEL_CHAR_WIDTH + 10.;
        let spots = [0.5, 0.35, 0.65, 0.22, 0.78];
        let free: Vec<Rect> = curves(&route.points)
            // Between rows, not where it runs through one.
            .filter(|(start, _, _, end)| start.1.min(end.1) % (NODE_HEIGHT + ROW_GAP) != 0.)
            .flat_map(|curve| spots.map(|t| along(curve, t)))
            .map(|(x, y)| Rect {
                // Kept on the page.
                x: (x - label_width / 2.).clamp(0., (width - label_width).max(0.)),
                y: y - LABEL_HEIGHT / 2.,
                width: label_width,
                height: LABEL_HEIGHT,
            })
            .filter(|spot| !taken.iter().any(|other| other.overlaps(spot)))
            .collect();
        let covers = |spot: &Rect| {
            drawn
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .filter(|(_, points)| points.iter().any(|point| spot.contains(*point)))
                .count()
        };
        // The first of those that cover the fewest arrows.
        route.label = free.into_iter().min_by_key(covers);
        taken.extend(route.label);
    }
}
