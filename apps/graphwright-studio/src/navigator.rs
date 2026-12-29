//! Module tree, search and filters.

use crate::{
    app::{Action, View},
    document::{self, Run},
    layout::Item,
    theme,
};
use eframe::egui::{self, Align, Color32, Layout, RichText, Sense, Ui};
use graphwright::{ModuleId, NodeId, engine::Outcome};
use std::collections::BTreeSet;

const ROW: f32 = 24.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Params,
    Requested,
    Published,
    Changed,
    Problems,
    NotUsed,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Params => "Parameters",
            Self::Requested => "Requested",
            Self::Published => "Published",
            Self::Changed => "Changed",
            Self::Problems => "Problems",
            Self::NotUsed => "Not used",
        }
    }

    fn accepts(self, view: &View, run: &Run, id: &NodeId) -> bool {
        let outcome = run.record(id).map(|record| record.outcome);
        match self {
            Self::All => true,
            Self::Params => run.node(id).is_some_and(|node| node.param.is_some()),
            Self::Published => run
                .node(id)
                .is_some_and(|node| node.published_shape.is_some()),
            Self::Requested => run
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.requested.contains(id)),
            Self::Changed => view.change(id).is_some(),
            Self::Problems => matches!(
                outcome,
                Some(Outcome::Failed | Outcome::Blocked | Outcome::MissingParam)
            ),
            Self::NotUsed => outcome == Some(Outcome::Skipped),
        }
    }
}

#[derive(Default)]
pub struct Navigator {
    pub search: String,
    pub filter: Filter,
    /// Modules closed while a filter is active. The others stand open.
    closed: BTreeSet<ModuleId>,
    reveal: bool,
}

pub fn nodes_in(run: &Run, module: &ModuleId) -> BTreeSet<NodeId> {
    let mut nodes = BTreeSet::new();
    let mut stack = vec![module];
    let mut visited = BTreeSet::new();
    while let Some(id) = stack.pop().filter(|id| visited.insert(*id)) {
        for item in run.children.get(id).into_iter().flatten() {
            match item {
                Item::Node(id) => {
                    nodes.insert(id.clone());
                }
                Item::Module(id) => stack.push(id),
            }
        }
    }
    nodes
}

struct Row {
    item: Item,
    depth: usize,
}

impl Navigator {
    pub fn reveal(&mut self) {
        self.reveal = true;
    }

    pub fn show(&mut self, ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("Search names and paths")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            for filter in [
                Filter::All,
                Filter::Params,
                Filter::Published,
                Filter::Requested,
                Filter::Changed,
                Filter::Problems,
                Filter::NotUsed,
            ] {
                let available = match filter {
                    Filter::Changed => view.document.difference.is_some(),
                    Filter::Requested | Filter::Problems | Filter::NotUsed => {
                        view.run.snapshot.is_some()
                    }
                    Filter::All | Filter::Params | Filter::Published => true,
                };
                if available
                    && ui
                        .selectable_value(&mut self.filter, filter, filter.label())
                        .changed()
                {
                    self.closed.clear();
                }
            }
        });
        ui.separator();
        let words = self.search.to_lowercase();
        let words: Vec<_> = words.split_whitespace().collect();
        // A search jumps to single items. A filter keeps the shape of the model.
        let flat = !words.is_empty();
        let filtered = !flat && self.filter != Filter::All;
        let (rows, found) = if flat {
            let rows = matches(view, self.filter, &words);
            let found = rows.len();
            (rows, found)
        } else if filtered {
            let found = matches(view, self.filter, &[]);
            let found: BTreeSet<_> = found.into_iter().map(|row| row.item).collect();
            if self.reveal && view.selected.is_some_and(|item| found.contains(item)) {
                self.closed.clear();
            }
            (branches(view, &found, &self.closed), found.len())
        } else {
            (tree(view), 0)
        };
        if flat || filtered {
            let plural = if found == 1 { "" } else { "es" };
            ui.weak(format!("{found} match{plural}"));
        }
        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if std::mem::take(&mut self.reveal)
            && let Some(at) = rows.iter().position(|row| Some(&row.item) == view.selected)
        {
            let row = ROW + ui.spacing().item_spacing.y;
            let middle = at as f32 * row - ui.available_height() / 2.0;
            area = area.vertical_scroll_offset(middle.max(0.0));
        }
        area.show_rows(ui, ROW, rows.len(), |ui, range| {
            for row in &rows[range] {
                let open = match &row.item {
                    Item::Module(id) if filtered => Some(!self.closed.contains(id)),
                    Item::Module(id) if !flat => Some(view.expanded.contains(id)),
                    _ => None,
                };
                if show_row(ui, view, row, flat, open, actions)
                    && let Item::Module(id) = &row.item
                {
                    if !filtered {
                        actions.push(Action::Toggle(id.clone()));
                    } else if !self.closed.remove(id) {
                        self.closed.insert(id.clone());
                    }
                }
            }
        });
    }
}

fn matches(view: &View, filter: Filter, words: &[&str]) -> Vec<Row> {
    let found = |path: &str, label: &str| {
        let text = format!("{path} {label}").to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let mut rows: Vec<(&str, Item)> = Vec::new();
    if filter == Filter::All {
        for (id, module) in &view.run.graph.modules {
            if module.parent.is_some() && found(&module.path, &module.label) {
                rows.push((&module.path, Item::Module(id.clone())));
            }
        }
    }
    for (id, node) in &view.run.graph.nodes {
        if filter.accepts(view, view.run, id) && found(&node.path, document::label(node)) {
            rows.push((&node.path, Item::Node(id.clone())));
        }
    }
    // Removed nodes exist only in the other run.
    if filter == Filter::Changed
        && let Some(difference) = &view.document.difference
    {
        let other = if view.showing_baseline {
            &view.document.run
        } else {
            &difference.baseline
        };
        for id in difference.changes.keys() {
            if view.run.node(id).is_none()
                && let Some(node) = other.node(id)
                && found(&node.path, document::label(node))
            {
                rows.push((&node.path, Item::Node(id.clone())));
            }
        }
    }
    rows.sort();
    let row = |(_, item)| Row { item, depth: 0 };
    rows.into_iter().map(row).collect()
}

/// The part of the tree that leads to these items, in either run.
fn branches(view: &View, found: &BTreeSet<Item>, closed: &BTreeSet<ModuleId>) -> Vec<Row> {
    let baseline = view.document.difference.as_ref().map(|d| &d.baseline);
    let runs = [view.run, &view.document.run].into_iter().chain(baseline);
    let runs: Vec<_> = runs.collect();
    let parent = |id: &ModuleId| {
        let mut modules = runs.iter().filter_map(|run| run.graph.modules.get(id));
        modules.next().and_then(|module| module.parent.as_ref())
    };
    let mut leading = BTreeSet::new();
    for item in found {
        let mut next = match item {
            Item::Node(id) => runs
                .iter()
                .find_map(|run| run.node(id))
                .map(|node| &node.module),
            Item::Module(id) => parent(id),
        };
        while let Some(id) = next.filter(|id| leading.insert(*id)) {
            next = parent(id);
        }
    }
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<(&Item, usize)> = Vec::new();
    let mut push = |stack: &mut Vec<_>, id: &ModuleId, depth| {
        let children = runs.iter().filter_map(|run| run.children.get(id)).flatten();
        let mut children: Vec<_> = children
            .filter(|item| match item {
                Item::Module(id) => leading.contains(id),
                Item::Node(_) => found.contains(*item),
            })
            .filter(|item| seen.insert(*item))
            .map(|item| (item, depth))
            .collect();
        children.reverse();
        stack.append(&mut children);
    };
    push(&mut stack, &view.run.graph.root, 0);
    while let Some((item, depth)) = stack.pop() {
        rows.push(Row {
            item: item.clone(),
            depth,
        });
        if let Item::Module(id) = item
            && !closed.contains(id)
        {
            push(&mut stack, id, depth + 1);
        }
    }
    rows
}

fn tree(view: &View) -> Vec<Row> {
    let children = &view.run.children;
    let mut rows = Vec::new();
    let mut stack = Vec::new();
    let push = |stack: &mut Vec<Row>, id: &ModuleId, depth| {
        for item in children.get(id).into_iter().flatten().rev() {
            let item = item.clone();
            stack.push(Row { item, depth });
        }
    };
    push(&mut stack, &view.run.graph.root, 0);
    while let Some(row) = stack.pop() {
        if let Item::Module(id) = &row.item
            && view.expanded.contains(id)
        {
            push(&mut stack, id, row.depth + 1);
        }
        rows.push(row);
    }
    rows
}

/// A name for an item, looking in the other run if this one lacks it.
pub fn name(view: &View, item: &Item, full: bool) -> String {
    let mut runs = std::iter::once(view.run)
        .chain(std::iter::once(&view.document.run))
        .chain(
            view.document
                .difference
                .as_ref()
                .map(|difference| &difference.baseline),
        );
    let found = match item {
        Item::Node(id) => runs.find_map(|run| run.node(id)).map(|node| {
            let name = if full {
                &node.path
            } else {
                document::label(node)
            };
            name.to_owned()
        }),
        Item::Module(id) => runs
            .find_map(|run| run.graph.modules.get(id))
            .map(|module| {
                let short = if module.label.is_empty() {
                    &module.name
                } else {
                    &module.label
                };
                if full { &module.path } else { short }.clone()
            }),
    };
    found.unwrap_or_else(|| "unknown".into())
}

fn color(view: &View, item: &Item) -> Color32 {
    match item {
        Item::Module(_) => theme::TEXT,
        Item::Node(id) => match (view.change(id), view.run.node(id)) {
            (Some(change), _) => theme::change(change),
            (None, Some(node)) if node.param.is_some() => theme::ACCENT,
            _ => theme::MUTED,
        },
    }
}

/// Returns whether to open or close a module.
fn show_row(
    ui: &mut Ui,
    view: &View,
    row: &Row,
    flat: bool,
    open: Option<bool>,
    actions: &mut Vec<Action>,
) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size([width, ROW].into(), Sense::click());
    let selected = view.selected == Some(&row.item);
    if selected || response.hovered() {
        let fill = if selected {
            ui.visuals().selection.bg_fill
        } else {
            theme::RAISED
        };
        ui.painter().rect_filled(rect, 4.0, fill);
    }
    let full = name(view, &row.item, true);
    let text = if flat {
        full.clone()
    } else {
        name(view, &row.item, false)
    };
    let mut toggled = false;
    let inner = rect.shrink2([4.0, 0.0].into());
    let mut line = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    line.add_space(row.depth as f32 * 14.0);
    if let Some(open) = open {
        let sign = if open { "−" } else { "+" };
        let button = egui::Button::new(RichText::new(sign).monospace())
            .frame(false)
            .min_size([16.0, ROW].into());
        toggled = line.add(button).clicked();
    } else if !flat {
        line.add_space(22.0);
    }
    line.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if let Item::Node(id) = &row.item {
            let note = match view.change(id) {
                Some(change) => change.describe().to_owned(),
                None => match view.run.value(id) {
                    document::Shown::Value(value) | document::Shown::Default(value) => {
                        document::brief(value)
                    }
                    document::Shown::Published(value) => document::published_text(value),
                    document::Shown::Missing(_) => String::new(),
                },
            };
            if !flat && note.chars().count() <= 18 {
                ui.add(egui::Label::new(RichText::new(note).weak().small()).selectable(false));
            }
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let mut text = RichText::new(text).color(color(view, &row.item));
            if matches!(row.item, Item::Module(_)) {
                text = text.strong();
            }
            ui.add(egui::Label::new(text).truncate().selectable(false));
        });
    });
    let response = response.on_hover_text(full);
    if response.clicked() && !toggled {
        actions.push(Action::Select(row.item.clone()));
    }
    toggled || response.double_clicked() && matches!(row.item, Item::Module(_))
}
