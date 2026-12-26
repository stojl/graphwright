//! Left-to-right placement of a partly expanded module tree.
//!
//! Each expanded module lays out its own children in layers, so a box always
//! sits to the right of the boxes it depends on within the same module.
//! Collapsing modules can introduce cycles, which are cut for placement only.

use eframe::egui::{Pos2, Rect, Vec2, vec2};
use graphwright::{ModuleId, NodeId, graph::Description};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

pub const BOX: Vec2 = vec2(176.0, 46.0);
pub const HEADER: f32 = 30.0;
const PADDING: f32 = 14.0;
const LAYER_GAP: f32 = 60.0;
const ROW_GAP: f32 = 12.0;
const LANE: f32 = 6.0;
const SWEEPS: usize = 4;
/// Larger collections stay closed in the overview.
const OPENED_TOGETHER: usize = 12;
/// Unconnected siblings beyond this many are arranged in a grid.
const COLUMN_LIMIT: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Item {
    Node(NodeId),
    Module(ModuleId),
}

#[derive(Debug)]
pub struct Placed {
    pub item: Item,
    pub rect: Rect,
    /// An open module drawn as a frame around its children.
    pub open: bool,
}

#[derive(Debug)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub path: Vec<Pos2>,
    /// The dependencies this line stands for, as (dependency, consumer).
    pub links: Vec<(NodeId, NodeId)>,
}

#[derive(Debug)]
pub struct Layout {
    /// Enclosing modules come before their contents.
    pub boxes: Vec<Placed>,
    pub edges: Vec<Edge>,
    /// The box that shows each node, which may be a collapsed module.
    pub shown_by: HashMap<NodeId, usize>,
}

impl Layout {
    /// The frame around the whole picture.
    pub fn bounds(&self) -> Rect {
        self.boxes[0].rect
    }

    pub fn position(&self, item: &Item) -> Option<usize> {
        self.boxes.iter().position(|placed| placed.item == *item)
    }
}

pub type Children = BTreeMap<ModuleId, Vec<Item>>;

/// Child boxes of every module, in member order for collections.
pub fn children(graph: &Description) -> Children {
    let mut children = Children::new();
    for (id, node) in &graph.nodes {
        let siblings = children.entry(node.module.clone()).or_default();
        siblings.push(Item::Node(id.clone()));
    }
    for (id, module) in &graph.modules {
        if let Some(parent) = &module.parent {
            let siblings = children.entry(parent.clone()).or_default();
            siblings.push(Item::Module(id.clone()));
        }
    }
    for (id, siblings) in &mut children {
        let members = graph.modules.get(id).and_then(|m| m.members.as_ref());
        let order: HashMap<_, _> = members.into_iter().flatten().zip(0..).collect();
        siblings.sort_by_cached_key(|item| match item {
            Item::Module(id) => (order.get(id).copied().unwrap_or(usize::MAX), item.clone()),
            Item::Node(_) => (usize::MAX, item.clone()),
        });
    }
    children
}

/// Open modules from the outside in while the picture fits in `room`. Members
/// of a collection open together or not at all.
pub fn overview(graph: &Description, room: Vec2) -> BTreeSet<ModuleId> {
    let children = children(graph);
    let mut expanded = BTreeSet::new();
    let mut queue = VecDeque::from([&graph.root]);
    while let Some(module) = queue.pop_front() {
        let inner = children.get(module).into_iter().flatten();
        let modules: Vec<_> = inner
            .filter_map(|item| match item {
                Item::Module(id) if children.contains_key(id) => Some(id),
                _ => None,
            })
            .collect();
        let alike = graph
            .modules
            .get(module)
            .is_some_and(|m| m.members.is_some());
        let step = if alike { modules.len().max(1) } else { 1 };
        for together in modules.chunks(step) {
            if together.len() > OPENED_TOGETHER {
                continue;
            }
            let mut wider = expanded.clone();
            wider.extend(together.iter().map(|&id| id.clone()));
            let size = layout(graph, &wider, None).bounds().size();
            if size.x <= room.x && size.y <= room.y {
                expanded = wider;
                queue.extend(together);
            }
        }
    }
    expanded
}

/// Where one module puts its children, relative to its own content corner.
#[derive(Default)]
struct Level {
    offsets: Vec<Vec2>,
    size: Vec2,
    /// Points that a line between two children passes through.
    lanes: HashMap<(usize, usize), Vec<Vec2>>,
    /// Points from the left border to a child, and from a child to the right.
    entering: HashMap<usize, Vec<Vec2>>,
    leaving: HashMap<usize, Vec<Vec2>>,
}

/// The lines that a module has to make room for, by child index.
#[derive(Default)]
struct Lines {
    inside: BTreeSet<(usize, usize)>,
    entering: BTreeSet<usize>,
    leaving: BTreeSet<usize>,
}

/// Place the expanded part of a graph, limited to `visible` nodes if given.
pub fn layout(
    graph: &Description,
    expanded: &BTreeSet<ModuleId>,
    visible: Option<&BTreeSet<NodeId>>,
) -> Layout {
    let mut tree = children(graph);
    if let Some(visible) = visible {
        let mut kept: BTreeSet<&ModuleId> = BTreeSet::new();
        for node in visible.iter().filter_map(|id| graph.nodes.get(id)) {
            let mut module = Some(&node.module);
            while let Some(id) = module.filter(|id| kept.insert(id)) {
                module = graph.modules.get(id).and_then(|m| m.parent.as_ref());
            }
        }
        for siblings in tree.values_mut() {
            siblings.retain(|item| match item {
                Item::Node(id) => visible.contains(id),
                Item::Module(id) => kept.contains(id),
            });
        }
    }

    // Boxes in preorder by depth, so parents always precede their children.
    struct Slot<'a> {
        item: Item,
        parent: Option<usize>,
        depth: usize,
        /// Index among the siblings in the parent.
        index: usize,
        children: Vec<usize>,
        open: Option<&'a ModuleId>,
    }
    let mut slots = vec![Slot {
        item: Item::Module(graph.root.clone()),
        parent: None,
        depth: 0,
        index: 0,
        children: Vec::new(),
        open: Some(&graph.root),
    }];
    let mut shown_by: HashMap<NodeId, usize> = HashMap::new();
    let mut at = 0;
    while at < slots.len() {
        if let Some(module) = slots[at].open {
            for (index, item) in tree.get(module).into_iter().flatten().enumerate() {
                let open = match item {
                    Item::Module(id) => expanded.get(id),
                    Item::Node(_) => None,
                };
                let slot = slots.len();
                slots[at].children.push(slot);
                slots.push(Slot {
                    item: item.clone(),
                    parent: Some(at),
                    depth: slots[at].depth + 1,
                    index,
                    children: Vec::new(),
                    open,
                });
            }
        }
        // Everything inside a closed box is shown by that box.
        if slots[at].open.is_none() {
            let mut stack = vec![&slots[at].item];
            while let Some(item) = stack.pop() {
                match item {
                    Item::Node(id) => {
                        shown_by.insert(id.clone(), at);
                    }
                    Item::Module(id) => stack.extend(tree.get(id).into_iter().flatten()),
                }
            }
        }
        at += 1;
    }

    let mut links: BTreeMap<(usize, usize), Vec<(NodeId, NodeId)>> = BTreeMap::new();
    for (id, node) in &graph.nodes {
        let Some(&to) = shown_by.get(id) else {
            continue;
        };
        for dependency in &node.dependencies {
            if let Some(&from) = shown_by.get(dependency)
                && from != to
            {
                let group = links.entry((from, to)).or_default();
                group.push((dependency.clone(), id.clone()));
            }
        }
    }
    // A line belongs to the innermost module containing both of its ends.
    let meet = |mut a: usize, mut b: usize| {
        loop {
            let (up_a, up_b) = (slots[a].parent, slots[b].parent);
            if up_a == up_b {
                return (up_a.expect("the root has no siblings"), a, b);
            }
            if slots[a].depth >= slots[b].depth {
                a = up_a.expect("deeper box has a parent");
            } else {
                b = up_b.expect("deeper box has a parent");
            }
        }
    };
    // The boxes from `inner` out to, but not including, `outer`.
    let climb = |inner: usize, outer: usize| {
        std::iter::successors(Some(inner), |&at| slots[at].parent)
            .take_while(move |&at| at != outer)
    };
    let mut lines: HashMap<usize, Lines> = HashMap::new();
    for &(from, to) in links.keys() {
        let (parent, a, b) = meet(from, to);
        let shared = lines.entry(parent).or_default();
        shared.inside.insert((slots[a].index, slots[b].index));
        for at in climb(from, a) {
            let module = slots[at].parent.expect("below the shared module");
            lines
                .entry(module)
                .or_default()
                .leaving
                .insert(slots[at].index);
        }
        for at in climb(to, b) {
            let module = slots[at].parent.expect("below the shared module");
            lines
                .entry(module)
                .or_default()
                .entering
                .insert(slots[at].index);
        }
    }

    let mut sizes = vec![BOX; slots.len()];
    let mut levels: HashMap<usize, Level> = HashMap::new();
    for at in (0..slots.len()).rev() {
        if slots[at].open.is_none() {
            continue;
        }
        let child_sizes: Vec<_> = slots[at].children.iter().map(|&c| sizes[c]).collect();
        let level = arrange(&child_sizes, lines.get(&at).unwrap_or(&Lines::default()));
        let content = level.size.max(vec2(BOX.x, 0.0));
        sizes[at] = content + vec2(2.0 * PADDING, HEADER + PADDING);
        levels.insert(at, level);
    }

    let mut corners = vec![Pos2::ZERO; slots.len()];
    let content = |corner: Pos2| corner + vec2(PADDING, HEADER);
    for at in 0..slots.len() {
        if let Some(level) = levels.get(&at) {
            for (&child, &offset) in slots[at].children.iter().zip(&level.offsets) {
                corners[child] = content(corners[at]) + offset;
            }
        }
    }
    let rect = |at: usize| Rect::from_min_size(corners[at], sizes[at]);
    let edges = links
        .into_iter()
        .map(|((from, to), links)| {
            let (parent, a, b) = meet(from, to);
            let mut path = vec![rect(from).right_center()];
            let mut follow = |module: usize, lanes: Option<&Vec<Vec2>>| {
                let origin = content(corners[module]);
                path.extend(lanes.into_iter().flatten().map(|&offset| origin + offset));
            };
            for at in climb(from, a) {
                let module = slots[at].parent.expect("below the shared module");
                follow(module, levels[&module].leaving.get(&slots[at].index));
            }
            let shared = (slots[a].index, slots[b].index);
            follow(parent, levels[&parent].lanes.get(&shared));
            let inward: Vec<_> = climb(to, b).collect();
            for at in inward.into_iter().rev() {
                let module = slots[at].parent.expect("below the shared module");
                follow(module, levels[&module].entering.get(&slots[at].index));
            }
            path.push(rect(to).left_center());
            Edge {
                from,
                to,
                path,
                links,
            }
        })
        .collect();
    Layout {
        edges,
        shown_by,
        boxes: slots
            .iter()
            .enumerate()
            .map(|(at, slot)| Placed {
                item: slot.item.clone(),
                rect: rect(at),
                open: slot.open.is_some(),
            })
            .collect(),
    }
}

/// An order that respects as many edges as possible, cutting cycles.
fn ordered(count: usize, edges: &BTreeSet<(usize, usize)>) -> Vec<usize> {
    let mut incoming = vec![0_usize; count];
    let mut next = vec![Vec::new(); count];
    for &(from, to) in edges {
        incoming[to] += 1;
        next[from].push(to);
    }
    let mut done = vec![false; count];
    let mut ready: VecDeque<_> = (0..count).filter(|&v| incoming[v] == 0).collect();
    let mut order = Vec::with_capacity(count);
    while order.len() < count {
        let vertex = ready.pop_front().unwrap_or_else(|| {
            (0..count)
                .filter(|&v| !done[v])
                .min_by_key(|&v| incoming[v])
                .expect("unordered vertex remains")
        });
        done[vertex] = true;
        order.push(vertex);
        for &to in &next[vertex] {
            incoming[to] -= 1;
            if incoming[to] == 0 && !done[to] {
                ready.push_back(to);
            }
        }
    }
    order
}

fn arrange(sizes: &[Vec2], lines: &Lines) -> Level {
    let edges = &lines.inside;
    let count = sizes.len();
    let order = ordered(count, edges);
    let mut rank = vec![0; count];
    for (position, &vertex) in order.iter().enumerate() {
        rank[vertex] = position;
    }
    let forward: Vec<_> = edges
        .iter()
        .copied()
        .filter(|&(from, to)| rank[from] < rank[to])
        .collect();
    let (mut before, mut after) = (vec![Vec::new(); count], vec![Vec::new(); count]);
    for &(from, to) in &forward {
        before[to].push(from);
        after[from].push(to);
    }

    let mut layer = vec![0_usize; count];
    for &vertex in &order {
        layer[vertex] = before[vertex]
            .iter()
            .map(|&v| layer[v] + 1)
            .max()
            .unwrap_or(0);
    }
    // Keep inputs next to their first use instead of all at the far left.
    for vertex in 0..count {
        if before[vertex].is_empty()
            && let Some(first) = after[vertex].iter().map(|&v| layer[v]).min()
        {
            layer[vertex] = first - 1;
        }
    }

    let (connected, loose): (Vec<_>, Vec<_>) =
        (0..count).partition(|&v| !before[v].is_empty() || !after[v].is_empty());
    let layers = connected.iter().map(|&v| layer[v] + 1).max().unwrap_or(0);

    // Lines that skip layers reserve a lane, shared by lines from one source.
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); layers];
    for &vertex in &connected {
        cells[layer[vertex]].push(vertex);
    }
    let mut lane_at: HashMap<(usize, usize), usize> = HashMap::new();
    let (mut left, mut right): (Vec<Vec<usize>>, Vec<Vec<usize>>) =
        (vec![Vec::new(); count], vec![Vec::new(); count]);
    for &(from, to) in &forward {
        let mut previous = from;
        for (column, cells) in cells
            .iter_mut()
            .enumerate()
            .take(layer[to])
            .skip(layer[from] + 1)
        {
            let lane = *lane_at.entry((from, column)).or_insert_with(|| {
                let lane = left.len();
                left.push(vec![previous]);
                right.push(Vec::new());
                right[previous].push(lane);
                cells.push(lane);
                lane
            });
            previous = lane;
        }
        left[to].push(previous);
        right[previous].push(to);
    }

    // Lines to and from the rest of the model need a way past other columns.
    let is_connected = |v: usize| !before[v].is_empty() || !after[v].is_empty();
    let mut through = |vertex: usize, columns: std::ops::Range<usize>, inward: bool| {
        let mut lanes: Vec<usize> = Vec::with_capacity(columns.len());
        for column in columns {
            let lane = left.len();
            left.push(Vec::new());
            right.push(Vec::new());
            cells[column].push(lane);
            lanes.push(lane);
        }
        let mut chain = lanes.clone();
        let end = if inward { chain.len() } else { 0 };
        chain.insert(end, vertex);
        for pair in chain.windows(2) {
            right[pair[0]].push(pair[1]);
            left[pair[1]].push(pair[0]);
        }
        (vertex, lanes)
    };
    let entering: Vec<_> = lines
        .entering
        .iter()
        .filter(|&&v| is_connected(v))
        .map(|&v| through(v, 0..layer[v], true))
        .collect();
    let leaving: Vec<_> = lines
        .leaving
        .iter()
        .filter(|&&v| is_connected(v))
        .map(|&v| through(v, layer[v] + 1..layers, false))
        .collect();

    // Reduce crossings by pulling each box toward its neighbours.
    let mut row = vec![0.0_f32; left.len()];
    let number = |cells: &[usize], row: &mut [f32]| {
        for (index, &vertex) in cells.iter().enumerate() {
            row[vertex] = index as f32 - cells.len() as f32 / 2.0;
        }
    };
    for cells in &cells {
        number(cells, &mut row);
    }
    for sweep in 0..SWEEPS {
        let leftward = sweep % 2 == 1;
        let neighbours = if leftward { &right } else { &left };
        for step in 0..layers {
            let column = if leftward { layers - 1 - step } else { step };
            let cells = &mut cells[column];
            let pull: HashMap<_, _> = cells
                .iter()
                .map(|&v| {
                    let near = &neighbours[v];
                    let mean = near.iter().map(|&n| row[n]).sum::<f32>() / near.len() as f32;
                    (v, if near.is_empty() { row[v] } else { mean })
                })
                .collect();
            cells.sort_by(|a, b| pull[a].total_cmp(&pull[b]));
            number(cells, &mut row);
        }
    }

    let size_of = |vertex: usize| sizes.get(vertex).copied().unwrap_or(vec2(0.0, LANE));
    let heights: Vec<f32> = cells
        .iter()
        .map(|cells| {
            let boxes: f32 = cells.iter().map(|&v| size_of(v).y).sum();
            boxes + ROW_GAP * cells.len().saturating_sub(1) as f32
        })
        .collect();
    let height = heights.iter().copied().fold(0.0, f32::max);
    let mut offsets = vec![Vec2::ZERO; left.len()];
    let mut columns = Vec::with_capacity(layers);
    let mut x = 0.0;
    for (cells, column_height) in cells.iter().zip(&heights) {
        let width = cells.iter().map(|&v| size_of(v).x).fold(0.0, f32::max);
        let mut y = (height - column_height) / 2.0;
        for &vertex in cells {
            offsets[vertex] = vec2(x, y);
            y += size_of(vertex).y + ROW_GAP;
        }
        columns.push((x, width));
        x += width + LAYER_GAP;
    }
    let mut size = vec2((x - LAYER_GAP).max(0.0), height);

    let across = |column: usize, lane: usize| {
        let y = offsets[lane].y + LANE / 2.0;
        let (x, width) = columns[column];
        [vec2(x, y), vec2(x + width, y)]
    };
    let mut lanes = HashMap::new();
    for &(from, to) in &forward {
        let points = (layer[from] + 1..layer[to])
            .flat_map(|column| across(column, lane_at[&(from, column)]))
            .collect();
        lanes.insert((from, to), points);
    }
    let points = |(vertex, lanes): (usize, Vec<usize>), first: usize| {
        let points = (first..).zip(lanes);
        let points = points.flat_map(|(column, lane)| across(column, lane));
        (vertex, points.collect::<Vec<_>>())
    };
    let entering = entering.into_iter().map(|line| points(line, 0)).collect();
    let leaving = leaving
        .into_iter()
        .map(|line| {
            let first = layer[line.0] + 1;
            points(line, first)
        })
        .collect();

    if !loose.is_empty() {
        let width = loose.iter().map(|&v| sizes[v].x).fold(0.0, f32::max) + ROW_GAP;
        let area: f32 = loose.iter().map(|&v| width * (sizes[v].y + ROW_GAP)).sum();
        let columns = if loose.len() <= COLUMN_LIMIT {
            1
        } else {
            ((area * 1.6).sqrt() / width).ceil().max(1.0) as usize
        };
        let mut y = if size.y > 0.0 { size.y + ROW_GAP } else { 0.0 };
        for cells in loose.chunks(columns) {
            let mut row_height = 0.0_f32;
            for (column, &vertex) in cells.iter().enumerate() {
                offsets[vertex] = vec2(column as f32 * width, y);
                size.x = size.x.max(offsets[vertex].x + sizes[vertex].x);
                row_height = row_height.max(sizes[vertex].y);
            }
            y += row_height + ROW_GAP;
        }
        size.y = y - ROW_GAP;
    }
    offsets.truncate(count);
    Level {
        offsets,
        size,
        lanes,
        entering,
        leaving,
    }
}
