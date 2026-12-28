//! Browse published results by module, next to the baseline if there is one.

use crate::{
    app::{Action, View},
    document::{self, Change, Run},
    layout::Item,
    navigator, theme,
};
use eframe::egui::{
    self, Align, Color32, Id, Layout, Pos2, Rect, Response, RichText, Sense, Shape as Mark, Stroke,
    Ui, pos2, vec2,
};
use graphwright::{
    ModuleId, NodeId, PublishedField, PublishedShape as Shape, PublishedValue as Value,
    graph::NodeDescription, publish::ScalarKind,
};
use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeSet, HashMap, HashSet},
};

const ROW: f32 = 28.0;
/// A table row with the change below each value.
const TALL_ROW: f32 = 42.0;
/// Text size of a change next to or below its value.
const REMARK: f32 = 11.0;
const INDENT: f32 = 18.0;
const CHART: f32 = 170.0;
const KEY_WIDTH: f32 = 130.0;
const COLUMN: std::ops::RangeInclusive<f32> = 120.0..=230.0;
/// Deeper modules than this only occur in damaged files.
const DEPTH: usize = 64;

/// What the reader has opened, and how tables are sorted.
#[derive(Default)]
pub struct Disclosure {
    open: HashSet<Id>,
    /// The column, and whether it runs from high to low.
    sort: HashMap<Id, (Id, bool)>,
}

impl Disclosure {
    /// Start with the results of the outermost modules that publish any.
    pub fn new(run: &Run) -> Self {
        let mut disclosure = Self::default();
        let mut level = vec![&run.graph.root];
        for _ in 0..DEPTH {
            let publishes = |id: &&ModuleId| !published(run, id).is_empty();
            if level.is_empty() || level.iter().any(publishes) {
                break;
            }
            level = level.into_iter().flat_map(|id| modules(run, id)).collect();
            // Table rows are readable without being opened.
            let row = |id: &ModuleId| {
                published(run, id)
                    .iter()
                    .any(|node| in_table(run, id, node))
            };
            let opened = level.iter().filter(|id| !row(id));
            disclosure.open.extend(opened.map(|id| module_id(id)));
        }
        if let Some(&module) = level.first() {
            let results = published(run, module).iter();
            disclosure
                .open
                .extend(results.map(|id| result_id(module, id)));
            // Collections right below it are worth seeing side by side at once.
            let tables = modules(run, module).filter(|id| {
                let mut members = modules(run, id);
                members.any(|id| {
                    published(run, id)
                        .iter()
                        .any(|node| in_table(run, id, node))
                })
            });
            disclosure.open.extend(tables.map(module_id));
        }
        disclosure
    }

    pub fn toggle(&mut self, id: Id) {
        if !self.open.remove(&id) {
            self.open.insert(id);
        }
    }

    pub fn reveal<'a>(&mut self, modules: impl IntoIterator<Item = &'a ModuleId>) {
        self.open.extend(modules.into_iter().map(module_id));
    }

    pub fn open_all(&mut self, run: &Run) {
        for (id, module) in &run.graph.modules {
            self.open.insert(module_id(id));
            let results = module.published.iter();
            self.open.extend(results.map(|node| result_id(id, node)));
        }
    }

    pub fn close_all(&mut self) {
        self.open.clear();
    }

    /// Ascending, then descending, then the published order.
    pub fn sort(&mut self, table: Id, column: Id) {
        match self.sort.get(&table) {
            Some(&(current, false)) if current == column => {
                self.sort.insert(table, (column, true));
            }
            Some(&(current, true)) if current == column => {
                self.sort.remove(&table);
            }
            _ => {
                self.sort.insert(table, (column, false));
            }
        }
    }
}

fn module_id(module: &ModuleId) -> Id {
    Id::new(("published module", module))
}

/// A parent can publish a child's result again, so the module is part of the identity.
fn result_id(module: &ModuleId, node: &NodeId) -> Id {
    Id::new(("published result", module, node))
}

fn published<'a>(run: &'a Run, module: &ModuleId) -> &'a [NodeId] {
    let module = run.graph.modules.get(module);
    module.map_or(&[], |module| module.published.as_slice())
}

fn modules<'a>(run: &'a Run, module: &ModuleId) -> impl Iterator<Item = &'a ModuleId> {
    let children = run.children.get(module).into_iter().flatten();
    children.filter_map(|item| match item {
        Item::Module(id) => Some(id),
        Item::Node(_) => None,
    })
}

/// Whether a module is a member of a collection and publishes this node itself.
pub fn in_table(run: &Run, module: &ModuleId, node: &NodeId) -> bool {
    let modules = &run.graph.modules;
    let parent = modules.get(module).and_then(|m| m.parent.as_ref());
    parent.is_some_and(|parent| modules[parent].members.is_some())
        && published(run, module).contains(node)
}

/// The candidate and then its baseline.
fn runs<'a>(view: &View<'a>) -> impl Iterator<Item = &'a Run> + use<'a> {
    let baseline = view.document.difference.as_ref().map(|d| &d.baseline);
    std::iter::once(&view.document.run).chain(baseline)
}

/// Items of both runs. Removed ones come last, as they do in published values.
fn merged<'a, T: Ord, I: Iterator<Item = &'a T>>(lists: impl Iterator<Item = I>) -> Vec<&'a T> {
    let mut seen = BTreeSet::new();
    lists.flatten().filter(|item| seen.insert(*item)).collect()
}

fn described<'a>(view: &View<'a>, id: &NodeId) -> Option<&'a NodeDescription> {
    view.run
        .node(id)
        .or_else(|| runs(view).find_map(|run| run.node(id)))
}

/// A value in both runs. A single run only has the second.
#[derive(Clone, Copy)]
struct Pair<'a> {
    before: Option<&'a Value>,
    after: Option<&'a Value>,
    compared: bool,
}

impl<'a> Pair<'a> {
    fn of(view: &View<'a>, id: &NodeId) -> Self {
        let value = |run: &'a Run| run.record(id)?.published.as_deref();
        let Some(difference) = &view.document.difference else {
            return Self {
                before: None,
                after: value(view.run),
                compared: false,
            };
        };
        if !document::same_shape(&difference.baseline, &view.document.run, id) {
            return Self {
                before: None,
                after: value(view.run),
                compared: false,
            };
        }
        Self {
            before: value(&difference.baseline),
            after: value(&view.document.run),
            compared: true,
        }
    }

    fn map(self, part: impl Fn(&'a Value) -> Option<&'a Value>) -> Self {
        Self {
            before: self.before.and_then(&part),
            after: self.after.and_then(&part),
            compared: self.compared,
        }
    }

    fn field(self, key: &str) -> Self {
        self.map(|value| match value {
            Value::Record(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            Value::Empty | Value::NotApplicable => Some(value),
            _ => None,
        })
    }

    fn payload(self, variant: &str) -> Self {
        self.map(|value| match value {
            Value::Variant(key, payload) if key == variant => Some(&**payload),
            _ => None,
        })
    }

    fn shown(self) -> Option<&'a Value> {
        self.after.or(self.before)
    }

    fn changed(self) -> bool {
        self.compared
            && match (self.before, self.after) {
                (Some(before), Some(after)) => !document::same(before, after),
                (before, after) => before.is_some() != after.is_some(),
            }
    }

    /// Members by key or position. Removed ones come last.
    fn entries(self) -> Vec<(Cow<'a, str>, Self)> {
        let pair = |before, after| Self {
            before,
            after,
            compared: self.compared,
        };
        if let Some(Value::Collection(_)) = self.shown() {
            let items = |value: Option<&'a Value>| match value {
                Some(Value::Collection(items)) => items.as_slice(),
                _ => &[],
            };
            let (before, after) = (items(self.before), items(self.after));
            let mut left: HashMap<_, _> = before.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let mut entries: Vec<_> = after
                .iter()
                .map(|(key, value)| {
                    let old = left.remove(key.as_str());
                    (Cow::Borrowed(key.as_str()), pair(old, Some(value)))
                })
                .collect();
            let removed = before.iter().filter(|(key, _)| left.contains_key(&**key));
            entries.extend(removed.map(|(key, v)| (key.as_str().into(), pair(Some(v), None))));
            return entries;
        }
        let items = |value: Option<&'a Value>| match value {
            Some(Value::Series(items)) => items.as_slice(),
            _ => &[],
        };
        let (before, after) = (items(self.before), items(self.after));
        (0..before.len().max(after.len()))
            .map(|i| (i.to_string().into(), pair(before.get(i), after.get(i))))
            .collect()
    }
}

fn bare(shape: &Shape) -> &Shape {
    match shape {
        Shape::Optional(inner) => bare(inner),
        shape => shape,
    }
}

fn is_number(shape: &Shape) -> bool {
    use ScalarKind::{Float, Signed, Unsigned};
    matches!(bare(shape), Shape::Scalar(Signed | Unsigned | Float))
}

fn is_curve(shape: &Shape) -> bool {
    matches!(bare(shape), Shape::Series(inner) if is_number(inner))
}

/// Whether there is more to see than one line can say.
fn has_parts(shape: &Shape, pair: Pair) -> bool {
    match (bare(shape), pair.shown()) {
        (_, None | Some(Value::Empty | Value::NotApplicable)) | (Shape::Scalar(_), _) => false,
        (Shape::Record(fields), _) => !fields.is_empty(),
        (Shape::Union(variants), Some(Value::Variant(key, _))) => {
            let variant = variants.iter().find(|variant| variant.key == *key);
            variant.is_some_and(
                |variant| !matches!(&variant.shape, Shape::Record(fields) if fields.is_empty()),
            )
        }
        (_, Some(Value::Series(items))) => !items.is_empty() || pair.changed(),
        (_, Some(Value::Collection(items))) => !items.is_empty() || pair.changed(),
        _ => false,
    }
}

fn number(value: Option<&Value>) -> Option<f64> {
    let value = match value? {
        Value::Signed(value) => *value as f64,
        Value::Unsigned(value) => *value as f64,
        Value::Float(value) => *value,
        _ => return None,
    };
    value.is_finite().then_some(value)
}

fn numbers(value: Option<&Value>) -> Vec<Option<f64>> {
    match value {
        Some(Value::Series(items)) => items.iter().map(|item| number(Some(item))).collect(),
        _ => Vec::new(),
    }
}

/// A name for one side. Variants show their label rather than their key.
fn text(shape: &Shape, value: Option<&Value>) -> String {
    match (bare(shape), value) {
        (_, None) => "none".into(),
        (Shape::Union(variants), Some(Value::Variant(key, _))) => variants
            .iter()
            .find(|variant| variant.key == *key)
            .map_or(key, |variant| &variant.label)
            .clone(),
        (_, Some(value)) => document::published_text(value),
    }
}

fn delta(pair: Pair) -> Option<String> {
    document::change_between(number(pair.before)?, number(pair.after)?)
}

struct Filter<'a> {
    words: &'a [&'a str],
    only_changed: bool,
}

impl Filter<'_> {
    fn finds(&self, view: &View, id: &NodeId) -> bool {
        described(view, id).is_some_and(|node| {
            let name = format!("{} {}", node.path, document::label(node)).to_lowercase();
            self.words.iter().all(|word| name.contains(word))
        })
    }
}

/// A module of either run with results that match the search.
struct Section<'a> {
    module: &'a ModuleId,
    results: Vec<&'a NodeId>,
    inner: Vec<Section<'a>>,
    total: usize,
    changed: usize,
    /// Inner modules left out because nothing in them changed.
    unchanged: usize,
}

fn sections<'a>(
    view: &View<'a>,
    module: &'a ModuleId,
    filter: &Filter,
    depth: usize,
) -> Option<Section<'a>> {
    if depth > DEPTH {
        return None;
    }
    let results = merged(runs(view).map(|run| published(run, module).iter()));
    let results: Vec<_> = results
        .into_iter()
        .filter(|id| filter.finds(view, id))
        .collect();
    let inner = merged(runs(view).map(|run| modules(run, module)));
    let mut inner: Vec<_> = inner
        .into_iter()
        .filter_map(|id| sections(view, id, filter, depth + 1))
        .collect();
    let own = results.iter().filter(|id| view.change(id).is_some());
    let total = results.len() + inner.iter().map(|s| s.total).sum::<usize>();
    let changed = own.count() + inner.iter().map(|s| s.changed).sum::<usize>();
    let all = inner.len();
    if filter.only_changed {
        inner.retain(|section| section.changed > 0);
    }
    let section = Section {
        module,
        unchanged: all - inner.len(),
        results,
        inner,
        total,
        changed,
    };
    (section.total > 0).then_some(section)
}

/// Something every row of a table has.
struct Column<'a> {
    key: &'a str,
    label: &'a str,
    shape: &'a Shape,
    /// Names the variant of a row. Its payload is shown elsewhere.
    kind: bool,
}

impl<'a> Column<'a> {
    fn new((key, label, shape): Part<'a>) -> Self {
        Self {
            key,
            label,
            shape,
            kind: false,
        }
    }
}

/// The key, label and shape of a field or result. Two variants or modules have
/// the same one only if all of these agree.
type Part<'a> = (&'a str, &'a str, &'a Shape);

/// The parts that all lists have, in the order of the first.
fn shared<'a>(lists: &[Vec<Part<'a>>]) -> Vec<Part<'a>> {
    let Some((first, rest)) = lists.split_first() else {
        return Vec::new();
    };
    let common = first
        .iter()
        .filter(|part| rest.iter().all(|l| l.contains(part)));
    common.copied().collect()
}

fn variant_parts(variant: &PublishedField) -> Vec<Part<'_>> {
    match bare(&variant.shape) {
        Shape::Record(fields) => fields
            .iter()
            .map(|field| (field.key.as_str(), field.label.as_str(), &field.shape))
            .collect(),
        _ => vec![(&variant.key, &variant.label, &variant.shape)],
    }
}

/// A part of an entry, looking through its variant if it has one.
fn part_of<'a>(entry: &'a Value, key: &str) -> Option<&'a Value> {
    match entry {
        Value::Record(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        Value::Variant(variant, payload) => match &**payload {
            Value::Record(_) | Value::Empty | Value::NotApplicable => part_of(payload, key),
            payload => (variant == key).then_some(payload),
        },
        Value::Empty | Value::NotApplicable => Some(entry),
        _ => None,
    }
}

fn variant(entry: Option<&Value>) -> Option<&str> {
    match entry {
        Some(Value::Variant(key, _)) => Some(key),
        _ => None,
    }
}

/// What one row has in one column.
struct Cell<'a> {
    pair: Pair<'a>,
    /// The result itself, if the row is a module.
    node: Option<&'a NodeId>,
}

/// What a row has beyond the shared columns.
enum Extra<'a> {
    Part(Part<'a>, Pair<'a>),
    /// What it had as another variant in the baseline.
    Before(&'a str, Vec<(Part<'a>, Pair<'a>)>),
    Result(&'a NodeId),
}

struct Row<'a, 's> {
    id: Id,
    name: Cow<'a, str>,
    /// It exists only in the candidate, or only in the baseline.
    note: Option<&'static str>,
    changed: bool,
    cells: Vec<Cell<'a>>,
    extras: Vec<Extra<'a>>,
    section: Option<&'s Section<'a>>,
}

/// Members of a collection side by side, whether they are modules or entries
/// of a published value. Variants and modules may differ, so the columns are
/// what all rows have and a row opens to the rest.
struct Table<'a, 's> {
    key: &'static str,
    columns: Vec<Column<'a>>,
    rows: Vec<Row<'a, 's>>,
    hidden: usize,
    compared: bool,
}

fn only_in(compared: bool, before: bool, after: bool) -> Option<&'static str> {
    match (compared, before, after) {
        (true, false, true) => Some("added"),
        (true, true, false) => Some("removed"),
        _ => None,
    }
}

impl<'a, 's> Table<'a, 's> {
    fn of_entries(id: Id, key: &'static str, inner: &'a Shape, pair: Pair<'a>) -> Self {
        let entries = pair.entries();
        let inner = bare(inner);
        let mut columns = Vec::new();
        let mut variants: &[PublishedField] = &[];
        match inner {
            Shape::Record(fields) if !fields.is_empty() => {
                let fields = fields.iter().map(|f| (&*f.key, &*f.label, &f.shape));
                columns.extend(fields.map(Column::new));
            }
            Shape::Union(all) => {
                variants = all;
                columns.push(Column {
                    kind: true,
                    ..Column::new(("", "Type", inner))
                });
                let sides = entries
                    .iter()
                    .flat_map(|(_, pair)| [pair.before, pair.after]);
                let used: HashSet<_> = sides.filter_map(variant).collect();
                let used = all.iter().filter(|variant| used.contains(&*variant.key));
                let parts: Vec<_> = used.map(variant_parts).collect();
                columns.extend(shared(&parts).into_iter().map(Column::new));
            }
            _ => columns.push(Column::new(("", "Value", inner))),
        }
        let whole = variants.is_empty() && !matches!(inner, Shape::Record(f) if !f.is_empty());
        let rows = entries.into_iter().map(|(name, entry)| {
            let same_variant = variant(entry.before) == variant(entry.after);
            let cells = columns.iter().map(|column| {
                let pair = match column.kind {
                    // The payload reports its own changes.
                    true if same_variant => Pair {
                        before: entry.after,
                        ..entry
                    },
                    true => entry,
                    false if whole => entry,
                    false => entry.map(|value| part_of(value, column.key)),
                };
                Cell { pair, node: None }
            });
            let cells = cells.collect();
            let find = |value| {
                let key = variant(value)?;
                variants.iter().find(|variant| variant.key == key)
            };
            let own = |variant: Option<&'a PublishedField>| {
                let mut parts = variant.map_or(Vec::new(), variant_parts);
                parts.retain(|(key, label, shape)| {
                    let mut columns = columns.iter().filter(|column| !column.kind);
                    !columns.any(|c| c.key == *key && c.label == *label && c.shape == *shape)
                });
                parts
            };
            let extras = own(find(entry.shown())).into_iter().map(|part| {
                // Another variant's fields are no baseline for this one's.
                let mut pair = entry.map(|value| part_of(value, part.0));
                if !same_variant {
                    pair = Pair {
                        before: None,
                        after: pair.shown(),
                        compared: false,
                    };
                }
                Extra::Part(part, pair)
            });
            let mut extras: Vec<_> = extras.collect();
            if !same_variant
                && entry.after.is_some()
                && let Some(old) = find(entry.before)
            {
                let value = |key| entry.before.and_then(|value| part_of(value, key));
                let parts = own(Some(old)).into_iter().map(|part| {
                    let pair = Pair {
                        before: None,
                        after: value(part.0),
                        compared: false,
                    };
                    (part, pair)
                });
                extras.push(Extra::Before(&old.label, parts.collect()));
            }
            Row {
                id: id.with(&name),
                note: only_in(
                    entry.compared,
                    entry.before.is_some(),
                    entry.after.is_some(),
                ),
                changed: entry.changed(),
                cells,
                extras,
                name,
                section: None,
            }
        });
        Self {
            key,
            rows: rows.collect(),
            columns,
            hidden: 0,
            compared: pair.compared,
        }
    }

    fn of_modules(view: &View<'a>, collection: &'s Section<'a>) -> Self {
        let baseline = view.document.difference.as_ref().map(|d| &d.baseline);
        let part = |module: &ModuleId, id: &'a NodeId| -> Option<Part<'a>> {
            let node = described(view, id)?;
            let shape = node.published_shape.as_ref()?;
            if &node.module == module {
                return Some((&node.local_key, document::label(node), shape));
            }
            // A result of an inner module goes by its place in this one.
            let path = runs(view).find_map(|run| run.graph.modules.get(module));
            let path = path.and_then(|module| node.path.strip_prefix(&module.path));
            let path = path.map_or(&*node.path, |path| path.trim_start_matches('.'));
            Some((path, path, shape))
        };
        let parts = |section: &Section<'a>| -> Vec<(Part<'a>, &'a NodeId)> {
            let results = section.results.iter();
            let parts = results.filter_map(|id| Some((part(section.module, id)?, *id)));
            parts.collect()
        };
        let lists: Vec<_> = collection.inner.iter().map(parts).collect();
        let only: Vec<Vec<_>> = lists
            .iter()
            .map(|list| list.iter().map(|(part, _)| *part).collect())
            .collect();
        let common = shared(&only);
        let rows = collection.inner.iter().zip(lists).map(|(section, list)| {
            let find = |part| list.iter().find(|(other, _)| other == part);
            let cells = common.iter().filter_map(find).map(|(_, id)| Cell {
                pair: Pair::of(view, id),
                node: Some(*id),
            });
            let extras = list.iter().filter(|(part, _)| !common.contains(part));
            let exists = |run: &Run| run.graph.modules.contains_key(section.module);
            let item = Item::Module(section.module.clone());
            Row {
                id: module_id(section.module),
                name: navigator::name(view, &item, false).into(),
                note: only_in(
                    baseline.is_some(),
                    baseline.is_some_and(exists),
                    exists(&view.document.run),
                ),
                changed: section.changed > 0,
                cells: cells.collect(),
                extras: extras.map(|(_, id)| Extra::Result(id)).collect(),
                section: Some(section),
            }
        });
        Self {
            key: "Key",
            rows: rows.collect(),
            columns: common.iter().copied().map(Column::new).collect(),
            hidden: collection.unchanged,
            compared: baseline.is_some(),
        }
    }

    /// Titles and their identities. The first is the key.
    fn titles(&self) -> impl Iterator<Item = (Id, &'a str)> {
        let columns = self.columns.iter();
        let columns = columns.map(|column| (Id::new((column.key, column.label)), column.label));
        std::iter::once((Id::NULL, self.key)).chain(columns)
    }

    fn sort(&mut self, (title, descending): (Id, bool)) {
        let Some(at) = self.titles().position(|(id, _)| id == title) else {
            return;
        };
        if at > 0 {
            let shape = self.columns[at - 1].shape;
            self.rows.sort_by_cached_key(|row| {
                let value = row.cells[at - 1].pair.shown();
                Sortable(number(value), text(shape, value))
            });
        } else if self.key == "Key" {
            // Positions are already in order, and as text 10 would precede 2.
            self.rows.sort_by(|a, b| a.name.cmp(&b.name));
        }
        if descending {
            self.rows.reverse();
        }
    }

    /// One scale per column of curves, so that rows can be compared.
    fn scales(&self) -> Vec<Option<Scale>> {
        let columns = self.columns.iter().enumerate();
        let scale = |(at, column): (usize, &Column)| {
            let pairs = self.rows.iter().map(|row| row.cells[at].pair);
            is_curve(column.shape).then(|| Scale::of(pairs)).flatten()
        };
        columns.map(scale).collect()
    }
}

#[derive(Default)]
pub struct Results {
    search: String,
    only_changed: bool,
    reveal: bool,
}

impl Results {
    pub fn reveal(&mut self) {
        self.reveal = true;
    }

    pub fn show(&mut self, ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
        let compared = view.document.difference.is_some();
        let frame = egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 6));
        frame.show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let search = egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Find a result")
                    .background_color(theme::SURFACE)
                    .desired_width(200.0);
                ui.add(search);
                if ui.button("Open all").clicked() {
                    actions.push(Action::OpenResults(true));
                }
                if ui.button("Close all").clicked() {
                    actions.push(Action::OpenResults(false));
                }
                if compared {
                    ui.separator();
                    ui.checkbox(&mut self.only_changed, "Only changed");
                }
            });
        });
        let words = self.search.to_lowercase();
        let words: Vec<_> = words.split_whitespace().collect();
        let only_changed = self.only_changed && compared;
        let filter = Filter {
            words: &words,
            only_changed,
        };
        let root = &view.run.graph.root;
        let found = sections(view, root, &filter, 0);
        let found = found.filter(|section| !only_changed || section.changed > 0);
        let mut draw = Draw {
            view,
            actions,
            only_changed,
            filtered: only_changed || !words.is_empty(),
            reveal: std::mem::take(&mut self.reveal),
        };
        egui::ScrollArea::vertical()
            .id_salt("results")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let frame = egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 8));
                frame.show(ui, |ui| match &found {
                    Some(section) => {
                        ui.heading(navigator::name(view, &Item::Module(root.clone()), false));
                        ui.weak(format!("{} in the whole model", counted(section)));
                        ui.add_space(6.0);
                        draw.section(ui, section, 0);
                        ui.add_space(24.0);
                    }
                    None if draw.filtered => {
                        ui.weak("No published result matches.");
                    }
                    None => {
                        ui.heading("Nothing is published");
                        ui.label("Add publish { … } to a module to choose the results shown here.");
                    }
                });
            });
    }
}

fn counted(section: &Section) -> String {
    let plural = if section.total == 1 { "" } else { "s" };
    let mut text = format!("{} result{plural}", section.total);
    if section.changed > 0 {
        text += &format!(" ({} changed)", section.changed);
    }
    text
}

/// One published value on its own, for the inspector.
pub fn inspect(ui: &mut Ui, view: &View, id: &NodeId, actions: &mut Vec<Action>) {
    let Some(shape) = view.run.node(id).and_then(|n| n.published_shape.as_ref()) else {
        return;
    };
    let mut draw = Draw {
        view,
        actions,
        only_changed: false,
        filtered: false,
        reveal: false,
    };
    let pair = Pair::of(view, id);
    draw.parts(ui, Id::new(("inspected", id)), shape, pair);
    draw.note(ui, id, pair);
}

struct Draw<'a, 'v> {
    view: &'a View<'v>,
    actions: &'a mut Vec<Action>,
    only_changed: bool,
    /// Modules stand open while a filter is active.
    filtered: bool,
    reveal: bool,
}

impl<'v> Draw<'_, 'v> {
    fn is_open(&self, id: Id) -> bool {
        self.view.disclosure.open.contains(&id)
    }

    fn section(&mut self, ui: &mut Ui, section: &Section<'v>, depth: usize) {
        for id in &section.results {
            if !self.only_changed || self.view.change(id).is_some() {
                self.result(ui, section.module, id, depth);
            }
        }
        self.inner(ui, section, depth);
    }

    fn inner(&mut self, ui: &mut Ui, section: &Section<'v>, depth: usize) {
        let collection = runs(self.view)
            .filter_map(|run| run.graph.modules.get(section.module))
            .any(|module| module.members.is_some());
        // Members without results of their own have nothing to put side by side.
        if collection
            && section
                .inner
                .iter()
                .any(|member| !member.results.is_empty())
        {
            let table = Table::of_modules(self.view, section);
            let id = module_id(section.module).with("members");
            ui.horizontal(|ui| {
                ui.add_space(INDENT * depth as f32);
                ui.vertical(|ui| self.table(ui, id, table));
            });
            return;
        }
        for inner in &section.inner {
            let item = Item::Module(inner.module.clone());
            let id = module_id(inner.module);
            let open = self.filtered || self.is_open(id);
            let name = navigator::name(self.view, &item, false);
            let selected = self.view.selected == Some(&item);
            let title = RichText::new(name).strong();
            let response = row(ui, depth, Some(open), selected, title, |ui| {
                let color = if inner.changed > 0 {
                    theme::CHANGED
                } else {
                    theme::MUTED
                };
                ui.add(quiet(RichText::new(counted(inner)).color(color)));
            });
            self.follow(ui, &response, selected);
            if response.clicked() {
                self.actions.push(Action::Select(item));
                if !self.filtered {
                    self.actions.push(Action::ToggleResult(id));
                }
            }
            if open {
                self.section(ui, inner, depth + 1);
            }
        }
    }

    fn follow(&self, ui: &Ui, response: &Response, selected: bool) {
        if self.reveal && selected {
            ui.scroll_to_rect(response.rect, None);
        }
    }

    fn result(&mut self, ui: &mut Ui, module: &ModuleId, node: &NodeId, depth: usize) {
        let view = self.view;
        let Some(description) = described(view, node) else {
            return;
        };
        let Some(shape) = &description.published_shape else {
            return;
        };
        let id = result_id(module, node);
        let pair = Pair::of(view, node);
        let item = Item::Node(node.clone());
        let selected = view.selected == Some(&item);
        let label = if &description.module == module {
            document::label(description)
        } else {
            &description.path
        };
        let open = has_parts(shape, pair).then(|| self.is_open(id));
        let response = row(ui, depth, open, selected, RichText::new(label), |ui| {
            if pair.shown().is_some() {
                summary(ui, shape, pair);
            } else {
                ui.add(quiet(RichText::new(view.run.text(node)).weak()));
            }
        });
        self.follow(ui, &response, selected);
        if response.clicked() {
            self.actions.push(Action::Select(item));
            if open.is_some() {
                self.actions.push(Action::ToggleResult(id));
            }
        }
        if open == Some(true) {
            indented(ui, depth, |ui| {
                self.parts(ui, id, shape, pair);
                self.note(ui, node, pair);
            });
        }
    }

    /// Say so when the published part does not account for a difference.
    fn note(&self, ui: &mut Ui, id: &NodeId, pair: Pair) {
        let change = self.view.change(id);
        if self.view.document.difference.is_some() && !pair.compared {
            ui.weak("What it publishes differs between the runs, so only one is shown.");
        } else if matches!(change, Some(Change::Changed | Change::Unknown)) && !pair.changed() {
            ui.weak(
                "What is published is the same in both runs, but the order of its entries or an \
                 unpublished part may differ.",
            );
        }
    }

    /// A labelled part of a larger value.
    fn part(&mut self, ui: &mut Ui, id: Id, label: &str, shape: &'v Shape, pair: Pair<'v>) {
        let open = has_parts(shape, pair).then(|| self.is_open(id));
        let response = row(ui, 0, open, false, RichText::new(label), |ui| {
            summary(ui, shape, pair)
        });
        if response.clicked() && open.is_some() {
            self.actions.push(Action::ToggleResult(id));
        }
        if open == Some(true) {
            indented(ui, 0, |ui| self.parts(ui, id, shape, pair));
        }
    }

    fn parts(&mut self, ui: &mut Ui, id: Id, shape: &'v Shape, pair: Pair<'v>) {
        match bare(shape) {
            Shape::Record(fields) => {
                for field in fields {
                    let pair = pair.field(&field.key);
                    if !self.only_changed || pair.changed() {
                        self.part(ui, id.with(&field.key), &field.label, &field.shape, pair);
                    }
                }
            }
            Shape::Union(variants) => {
                let Some(Value::Variant(key, _)) = pair.shown() else {
                    ui.label(text(shape, pair.shown()));
                    return;
                };
                if let Some(variant) = variants.iter().find(|variant| variant.key == *key) {
                    let payload = pair.payload(key);
                    self.part(ui, id.with(key), &variant.label, &variant.shape, payload);
                }
            }
            Shape::Series(inner) if is_number(inner) => {
                chart(ui, inner, pair);
                let values = id.with("values");
                let open = self.is_open(values);
                let title = RichText::new("Values").weak();
                if row(ui, 0, Some(open), false, title, |_| {}).clicked() {
                    self.actions.push(Action::ToggleResult(values));
                }
                if open {
                    self.entries(ui, values, "Position", inner, pair);
                }
            }
            Shape::Series(inner) => self.entries(ui, id, "Position", inner, pair),
            Shape::Collection(inner) => self.entries(ui, id, "Key", inner, pair),
            Shape::Scalar(_) | Shape::Optional(_) => {
                let color = if pair.changed() {
                    theme::CHANGED
                } else {
                    theme::TEXT
                };
                let shown = if pair.changed() {
                    let (before, after) = (text(shape, pair.before), text(shape, pair.after));
                    format!("{before} ➡ {after}")
                } else {
                    text(shape, pair.shown())
                };
                ui.label(RichText::new(shown).size(20.0).color(color));
                if let Some(delta) = delta(pair) {
                    ui.colored_label(theme::CHANGED, delta);
                }
            }
        }
    }

    fn entries(
        &mut self,
        ui: &mut Ui,
        id: Id,
        key: &'static str,
        inner: &'v Shape,
        pair: Pair<'v>,
    ) {
        let mut table = Table::of_entries(id, key, inner, pair);
        if self.only_changed {
            let all = table.rows.len();
            table.rows.retain(|row| row.changed);
            table.hidden = all - table.rows.len();
        }
        self.table(ui, id, table);
    }

    fn table(&mut self, ui: &mut Ui, id: Id, mut table: Table<'v, '_>) {
        let sort = self.view.disclosure.sort.get(&id).copied();
        if let Some(sort) = sort {
            table.sort(sort);
        }
        let scales = table.scales();
        let room = ui.available_width();
        let count = table.columns.len() as f32;
        let width = ((room - KEY_WIDTH) / count.max(1.0)).clamp(*COLUMN.start(), *COLUMN.end());
        let total = KEY_WIDTH + width * count;
        ui.push_id(id, |ui| {
            let mut rows = |ui: &mut Ui| {
                ui.set_min_width(total);
                ui.spacing_mut().item_spacing.y = 0.0;
                if let Some(title) = header(ui, &table, width, sort) {
                    self.actions.push(Action::SortResult(id, title));
                }
                for row in &table.rows {
                    let open = self.table_row(ui, &table, row, &scales, width);
                    if open {
                        indented(ui, 0, |ui| {
                            ui.set_max_width(room.min(total.max(420.0)) - INDENT);
                            self.details(ui, &table, row);
                        });
                    }
                }
            };
            if total > room {
                egui::ScrollArea::horizontal().show(ui, rows);
            } else {
                rows(ui);
            }
        });
        match table.hidden {
            0 => {}
            1 => {
                ui.weak("1 unchanged row is hidden");
            }
            hidden => {
                ui.weak(format!("{hidden} unchanged rows are hidden"));
            }
        }
    }

    /// Returns whether the row is open.
    fn table_row(
        &mut self,
        ui: &mut Ui,
        table: &Table<'v, '_>,
        row: &Row<'v, '_>,
        scales: &[Option<Scale>],
        width: f32,
    ) -> bool {
        let view = self.view;
        let inner = row.section.map_or(&[][..], |section| &section.inner);
        let structured = |at: usize| {
            let column = &table.columns[at];
            !column.kind && has_parts(column.shape, row.cells[at].pair)
        };
        let nested =
            !row.extras.is_empty() || !inner.is_empty() || (0..row.cells.len()).any(structured);
        // A match further inside must not stay out of sight.
        let forced = self.filtered && !inner.is_empty();
        let open = nested.then(|| forced || self.is_open(row.id));

        let picked = |node: Option<&NodeId>| match view.selected {
            Some(Item::Node(id)) => node == Some(id),
            _ => false,
        };
        let selected = match (view.selected, row.section) {
            (Some(Item::Module(id)), Some(section)) => id == section.module,
            _ => false,
        };
        let height = if table.compared { TALL_ROW } else { ROW };
        let size = vec2(KEY_WIDTH + width * row.cells.len() as f32, height);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        self.follow(
            ui,
            &response,
            selected || row.cells.iter().any(|cell| picked(cell.node)),
        );
        if ui.is_rect_visible(rect) {
            let fill = ui.visuals().selection.bg_fill;
            if selected {
                ui.painter().rect_filled(rect, 3.0, fill);
            } else if response.hovered() {
                ui.painter().rect_filled(rect, 3.0, theme::RAISED);
            }
            let line = Stroke::new(1.0_f32, theme::RAISED);
            ui.painter().hline(rect.x_range(), rect.bottom(), line);
            let within: usize = inner.iter().map(|section| section.changed).sum();
            let note = match row.note {
                Some(note) => Some(note.to_owned()),
                None => (within > 0).then(|| format!("{within} changed inside")),
            };
            name_cell(ui, rect, &row.name, note, open);
            for (at, (column, cell)) in table.columns.iter().zip(&row.cells).enumerate() {
                let rect = column_rect(rect, width, at);
                if picked(cell.node) {
                    ui.painter().rect_filled(rect.expand(3.0), 3.0, fill);
                }
                let missing = cell.node.filter(|_| cell.pair.after.is_none());
                let missing = missing.map(|id| view.document.run.text(id));
                let missing = missing.filter(|_| row.note != Some("removed"));
                value_cell(ui, rect, column.shape, cell.pair, missing, scales[at]);
            }
        }
        let pointed = ui.input(|input| input.pointer.hover_pos()).and_then(|pos| {
            (0..row.cells.len()).find(|at| column_rect(rect, width, *at).contains(pos))
        });
        let response = match pointed {
            Some(at) if response.hovered() => response.on_hover_ui_at_pointer(|ui| {
                let column = &table.columns[at];
                let title = format!("{} · {}", row.name, column.label);
                readout(ui, &title, column.shape, row.cells[at].pair);
            }),
            _ => response,
        };
        if response.clicked() {
            let result = pointed.and_then(|at| Some((at, row.cells[at].node?)));
            if let Some((at, node)) = result {
                self.actions.push(Action::Select(Item::Node(node.clone())));
                if structured(at) && open == Some(false) {
                    self.actions.push(Action::ToggleResult(row.id));
                }
            } else {
                if let Some(section) = row.section {
                    let item = Item::Module(section.module.clone());
                    self.actions.push(Action::Select(item));
                }
                if open.is_some() && !forced {
                    self.actions.push(Action::ToggleResult(row.id));
                }
            }
        }
        open == Some(true)
    }

    /// What does not fit in a table row, or what other rows do not have.
    fn details(&mut self, ui: &mut Ui, table: &Table<'v, '_>, row: &Row<'v, '_>) {
        for (column, cell) in table.columns.iter().zip(&row.cells) {
            if !column.kind && has_parts(column.shape, cell.pair) {
                ui.add_space(6.0);
                ui.label(RichText::new(column.label).strong());
                self.parts(ui, row.id.with(column.key), column.shape, cell.pair);
                if let Some(node) = cell.node {
                    self.note(ui, node, cell.pair);
                }
            }
        }
        for extra in &row.extras {
            match extra {
                Extra::Part((key, label, shape), pair) => {
                    self.part(ui, row.id.with(key), label, shape, *pair);
                }
                Extra::Before(variant, parts) => {
                    if parts.is_empty() {
                        continue;
                    }
                    ui.add_space(6.0);
                    ui.weak(format!("Before, as {variant}"));
                    for ((key, label, shape), pair) in parts {
                        // The new variant can have a field with the same key.
                        let id = row.id.with(("before", key));
                        self.part(ui, id, label, shape, *pair);
                    }
                }
                Extra::Result(id) => {
                    if let Some(section) = row.section {
                        self.result(ui, section.module, id, 0);
                    }
                }
            }
        }
        if let Some(section) = row.section {
            self.inner(ui, section, 0);
        }
        ui.add_space(8.0);
    }
}

/// Numbers in order, then everything else as text.
struct Sortable(Option<f64>, String);

impl Ord for Sortable {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.0, other.0) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => self.1.cmp(&other.1),
        }
    }
}

impl PartialOrd for Sortable {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Sortable {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Sortable {}

fn quiet(text: impl Into<egui::WidgetText>) -> egui::Label {
    egui::Label::new(text).truncate().selectable(false)
}

fn indented(ui: &mut Ui, depth: usize, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(INDENT * (depth + 1) as f32);
        ui.vertical(add);
    });
}

fn triangle(ui: &Ui, center: Pos2, down: bool) {
    let points = if down {
        [vec2(-4.0, -2.5), vec2(4.0, -2.5), vec2(0.0, 3.5)]
    } else {
        [vec2(-2.5, -4.0), vec2(3.5, 0.0), vec2(-2.5, 4.0)]
    };
    let points = points.map(|offset| center + offset).to_vec();
    let mark = Mark::convex_polygon(points, theme::MUTED, Stroke::NONE);
    ui.painter().add(mark);
}

fn within(ui: &mut Ui, rect: Rect, layout: Layout, add: impl FnOnce(&mut Ui)) {
    let builder = egui::UiBuilder::new().max_rect(rect).layout(layout);
    add(&mut ui.new_child(builder));
}

/// A full-width line that opens, with its value on the right.
fn row(
    ui: &mut Ui,
    depth: usize,
    open: Option<bool>,
    selected: bool,
    title: RichText,
    tail: impl FnOnce(&mut Ui),
) -> Response {
    let size = vec2(ui.available_width(), ROW);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    if selected || response.hovered() {
        let fill = if selected {
            ui.visuals().selection.bg_fill
        } else {
            theme::RAISED
        };
        ui.painter().rect_filled(rect, 4.0, fill);
    }
    let left = rect.left() + INDENT * depth as f32;
    if let Some(open) = open {
        triangle(ui, pos2(left + 9.0, rect.center().y), open);
    }
    let inner = Rect::from_min_max(pos2(left + INDENT, rect.top()), rect.max);
    let inner = inner.with_max_x(rect.right() - 8.0);
    within(ui, inner, Layout::right_to_left(Align::Center), |ui| {
        tail(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(quiet(title));
        });
    });
    response
}

/// How much of a changed structure differs.
fn extent(shape: &Shape, pair: Pair) -> String {
    if !matches!(bare(shape), Shape::Series(_) | Shape::Collection(_)) {
        return "changed".into();
    }
    let entries = pair.entries();
    let changed = entries.iter().filter(|(_, pair)| pair.changed()).count();
    format!("{changed} of {} changed", entries.len())
}

/// The end of a line, laid out from right to left.
fn summary(ui: &mut Ui, shape: &Shape, pair: Pair) {
    let changed = pair.changed();
    let structured = !matches!(bare(shape), Shape::Scalar(_) | Shape::Union(_));
    if structured {
        if changed {
            ui.add(quiet(
                RichText::new(extent(shape, pair)).color(theme::CHANGED),
            ));
        } else {
            ui.add(quiet(RichText::new(text(shape, pair.shown())).weak()));
        }
        if is_curve(shape) && ui.available_width() > 220.0 {
            let (rect, _) = ui.allocate_exact_size(vec2(110.0, ROW - 8.0), Sense::hover());
            sparkline(ui, rect, pair, None);
        }
        return;
    }
    if !changed {
        ui.add(quiet(RichText::new(text(shape, pair.shown())).strong()));
        return;
    }
    if let Some(delta) = delta(pair) {
        ui.add(quiet(
            RichText::new(delta).size(REMARK).color(theme::CHANGED),
        ));
    }
    let after = RichText::new(text(shape, pair.after)).strong();
    ui.add(quiet(after));
    let before = format!("{} ➡", text(shape, pair.before));
    ui.add(quiet(RichText::new(before).weak()));
}

fn column_rect(row: Rect, width: f32, at: usize) -> Rect {
    let left = row.left() + KEY_WIDTH + width * at as f32;
    let size = vec2(width, row.height());
    Rect::from_min_size(pos2(left, row.top()), size).shrink2(vec2(8.0, 3.0))
}

fn side(number: bool) -> Layout {
    if number {
        Layout::right_to_left(Align::Center)
    } else {
        Layout::left_to_right(Align::Center)
    }
}

/// Column titles. Returns the one that was clicked.
fn header(ui: &mut Ui, table: &Table, width: f32, sort: Option<(Id, bool)>) -> Option<Id> {
    let total = KEY_WIDTH + width * table.columns.len() as f32;
    let (row, _) = ui.allocate_exact_size(vec2(total, ROW), Sense::hover());
    ui.painter().rect_filled(row, 3.0, theme::RAISED);
    let mut clicked = None;
    for (at, (id, title)) in table.titles().enumerate() {
        let (number, rect) = match at.checked_sub(1) {
            Some(at) => (
                is_number(table.columns[at].shape),
                column_rect(row, width, at),
            ),
            None => {
                let rect = row.with_max_x(row.left() + KEY_WIDTH);
                (false, rect.shrink2(vec2(8.0, 3.0)))
            }
        };
        let response = ui.interact(rect, ui.id().with(("title", at)), Sense::click());
        let color = if response.hovered() {
            theme::TEXT
        } else {
            theme::MUTED
        };
        within(ui, rect, side(number), |ui| {
            if let Some((_, descending)) = sort.filter(|(sorted, _)| *sorted == id) {
                let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                let flip = if descending { 1.0 } else { -1.0 };
                let points = [vec2(-4.0, -2.5), vec2(4.0, -2.5), vec2(0.0, 3.5)];
                let points = points.map(|p| rect.center() + vec2(p.x, p.y * flip));
                let mark = Mark::convex_polygon(points.to_vec(), theme::ACCENT, Stroke::NONE);
                ui.painter().add(mark);
            }
            ui.add(quiet(RichText::new(title).color(color)));
        });
        if response.on_hover_text(format!("Sort by {title}")).clicked() {
            clicked = Some(id);
        }
    }
    clicked
}

fn name_cell(ui: &mut Ui, row: Rect, name: &str, note: Option<String>, open: Option<bool>) {
    if let Some(open) = open {
        triangle(ui, pos2(row.left() + 9.0, row.center().y), open);
    }
    let rect = Rect::from_min_max(
        pos2(row.left() + INDENT, row.top()),
        pos2(row.left() + KEY_WIDTH, row.bottom()),
    );
    stacked(ui, rect, false, RichText::new(name), note);
}

/// A value with a smaller remark below it.
fn stacked(ui: &mut Ui, rect: Rect, number: bool, main: RichText, below: Option<String>) {
    let Some(below) = below else {
        within(ui, rect, side(number), |ui| {
            ui.add(quiet(main));
        });
        return;
    };
    let middle = rect.center().y + 2.0;
    within(ui, rect.with_max_y(middle), side(number), |ui| {
        ui.add(quiet(main));
    });
    within(ui, rect.with_min_y(middle), side(number), |ui| {
        ui.add(quiet(
            RichText::new(below).size(REMARK).color(theme::CHANGED),
        ));
    });
}

fn value_cell(
    ui: &mut Ui,
    rect: Rect,
    shape: &Shape,
    pair: Pair,
    missing: Option<String>,
    scale: Option<Scale>,
) {
    let number = is_number(shape);
    if let Some(missing) = missing {
        let below = pair.before.filter(|_| pair.compared);
        let below = below.map(|before| format!("was {}", text(shape, Some(before))));
        stacked(ui, rect, number, RichText::new(missing).weak(), below);
        return;
    }
    if is_curve(shape) && has_parts(shape, pair) {
        sparkline(ui, rect.shrink2(vec2(0.0, 3.0)), pair, scale);
        return;
    }
    let main = match pair.shown() {
        None | Some(Value::Empty | Value::NotApplicable) => RichText::new("–").weak(),
        value => RichText::new(text(shape, value)),
    };
    // A whole added or removed row says so next to its name.
    let both = pair.before.is_some() && pair.after.is_some();
    let below = (both && pair.changed()).then(|| {
        let scalar = matches!(bare(shape), Shape::Scalar(_) | Shape::Union(_));
        delta(pair).unwrap_or_else(|| match text(shape, pair.before) {
            before if scalar && before != text(shape, pair.after) => format!("was {before}"),
            _ => extent(shape, pair),
        })
    });
    stacked(ui, rect, number, main, below);
}

/// Exact values, which the panels round.
fn exact(shape: &Shape, value: Option<&Value>) -> String {
    match value {
        None => "none".into(),
        Some(value @ (Value::Float(_) | Value::Signed(_) | Value::Unsigned(_))) => {
            value.to_string()
        }
        value => text(shape, value),
    }
}

fn readout(ui: &mut Ui, title: &str, shape: &Shape, pair: Pair) {
    ui.weak(title);
    if pair.compared {
        for (name, value, color) in [
            ("candidate", pair.after, theme::SERIES),
            ("baseline", pair.before, theme::CONTEXT),
        ] {
            ui.horizontal(|ui| {
                key(ui, color);
                ui.strong(exact(shape, value));
                ui.weak(name);
            });
        }
        if let Some(delta) = delta(pair) {
            ui.colored_label(theme::CHANGED, delta);
        }
    } else {
        ui.strong(exact(shape, pair.shown()));
    }
}

fn key(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 12.0), Sense::hover());
    let line = Stroke::new(2.0_f32, color);
    ui.painter().hline(rect.x_range(), rect.center().y, line);
}

/// The horizontal and vertical extent of some curves.
#[derive(Clone, Copy)]
struct Scale {
    count: usize,
    range: (f64, f64),
}

impl Scale {
    /// It includes zero if the numbers come close to it.
    fn of<'a>(pairs: impl IntoIterator<Item = Pair<'a>>) -> Option<Self> {
        let mut count = 0;
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        for pair in pairs {
            for value in [pair.before, pair.after] {
                let Some(Value::Series(items)) = value else {
                    continue;
                };
                count = count.max(items.len());
                for value in items.iter().filter_map(|item| number(Some(item))) {
                    low = low.min(value);
                    high = high.max(value);
                }
            }
        }
        if low > high {
            return None;
        }
        if low > 0.0 && low < 0.5 * high {
            low = 0.0;
        } else if high < 0.0 && high > 0.5 * low {
            high = 0.0;
        }
        if high <= low {
            let margin = if low == 0.0 { 1.0 } else { low.abs() * 0.1 };
            (low, high) = (low - margin, high + margin);
        }
        Some(Self {
            count,
            range: (low, high),
        })
    }
}

/// Draw a line that breaks at missing values. Crowded points are reduced to
/// the extremes that would be visible.
fn curve(
    ui: &Ui,
    values: &[Option<f64>],
    width: f32,
    at: impl Fn(usize, f64) -> Pos2,
    line: Stroke,
) {
    let step = (values.len() / (2.0 * width.max(1.0)) as usize).max(1);
    let mut points = Vec::new();
    let flush = |points: &mut Vec<Pos2>| {
        match points.as_slice() {
            [] => {}
            [point] => {
                ui.painter()
                    .circle_filled(*point, line.width + 1.0, line.color);
            }
            _ => {
                ui.painter().add(Mark::line(points.clone(), line));
            }
        }
        points.clear();
    };
    for (index, chunk) in values.chunks(step).enumerate() {
        let found = || {
            (index * step..)
                .zip(chunk)
                .filter_map(|(i, v)| Some((i, (*v)?)))
        };
        let low = found().min_by(|a, b| a.1.total_cmp(&b.1));
        let high = found().max_by(|a, b| a.1.total_cmp(&b.1));
        let (Some(low), Some(high)) = (low, high) else {
            flush(&mut points);
            continue;
        };
        let (first, last) = if low.0 <= high.0 {
            (low, high)
        } else {
            (high, low)
        };
        points.push(at(first.0, first.1));
        if last.0 != first.0 {
            points.push(at(last.0, last.1));
        }
    }
    flush(&mut points);
}

fn place(rect: Rect, scale: Scale) -> impl Fn(usize, f64) -> Pos2 {
    let (count, (low, high)) = (scale.count, scale.range);
    move |index, value| {
        let x = if count > 1 {
            index as f32 / (count - 1) as f32
        } else {
            0.5
        };
        // Halves keep the difference finite for the largest numbers.
        let y = (value / 2.0 - low / 2.0) / (high / 2.0 - low / 2.0);
        pos2(
            rect.left() + x * rect.width(),
            rect.bottom() - y as f32 * rect.height(),
        )
    }
}

/// A small curve, on its own scale unless there are others to compare it with.
fn sparkline(ui: &Ui, rect: Rect, pair: Pair, scale: Option<Scale>) {
    let (before, after) = (numbers(pair.before), numbers(pair.after));
    let Some(scale) = scale.or_else(|| Scale::of([pair])) else {
        return;
    };
    let rect = rect.shrink(2.0);
    let at = place(rect, scale);
    if pair.changed() {
        curve(
            ui,
            &before,
            rect.width(),
            &at,
            Stroke::new(1.0_f32, theme::CONTEXT),
        );
    }
    let values = if after.is_empty() { &before } else { &after };
    curve(
        ui,
        values,
        rect.width(),
        &at,
        Stroke::new(1.5_f32, theme::SERIES),
    );
}

/// Round numbers that divide a range into a few steps.
fn ticks((low, high): (f64, f64)) -> Vec<f64> {
    let rough = high / 3.0 - low / 3.0;
    let size = 10_f64.powf(rough.log10().floor());
    let steps = [1.0, 2.0, 2.5, 5.0, 10.0];
    let step = steps.map(|s| s * size).into_iter().find(|s| *s >= rough);
    let step = step.unwrap_or(rough);
    let first = (low / step).ceil();
    (0..8)
        .map(|index| (first + f64::from(index)) * step)
        .take_while(|value| *value <= high)
        .collect()
}

fn chart(ui: &mut Ui, inner: &Shape, pair: Pair) {
    let (before, after) = (numbers(pair.before), numbers(pair.after));
    let count = before.len().max(after.len());
    let changed = pair.changed();
    if pair.compared {
        ui.horizontal(|ui| {
            if changed {
                for (name, color) in [("candidate", theme::SERIES), ("baseline", theme::CONTEXT)] {
                    key(ui, color);
                    ui.weak(name);
                    ui.add_space(6.0);
                }
            } else {
                ui.weak("The same in both runs");
            }
        });
    }
    let size = vec2(ui.available_width().min(760.0), CHART);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let Some(scale) = Scale::of([pair]) else {
        ui.weak("There are no finite numbers to draw.");
        return;
    };
    let small = egui::FontId::proportional(11.0);
    let levels: Vec<_> = ticks(scale.range)
        .into_iter()
        .map(|value| {
            let text = document::float(value);
            let text = ui
                .painter()
                .layout_no_wrap(text, small.clone(), theme::MUTED);
            (value, text)
        })
        .collect();
    let labels = levels.iter().map(|(_, text)| text.size().x);
    let labels = labels.fold(0.0, f32::max);
    let plot = Rect::from_min_max(
        rect.min + vec2(labels + 10.0, 8.0),
        rect.max - vec2(10.0, 20.0),
    );
    let at = place(plot, scale);
    for (value, text) in levels {
        let y = at(0, value).y;
        let line = Stroke::new(1.0_f32, theme::RAISED);
        ui.painter().hline(plot.x_range(), y, line);
        let corner = pos2(plot.left() - 8.0 - text.size().x, y - text.size().y / 2.0);
        ui.painter().galley(corner, text, theme::MUTED);
    }
    let every = (count / 6).max(1);
    for index in (0..count).step_by(every) {
        let x = at(index, scale.range.0).x;
        let corner = pos2(x, plot.bottom() + 5.0);
        let align = egui::Align2::CENTER_TOP;
        let text = index.to_string();
        ui.painter()
            .text(corner, align, text, small.clone(), theme::MUTED);
    }
    if changed {
        curve(
            ui,
            &before,
            plot.width(),
            &at,
            Stroke::new(1.5_f32, theme::CONTEXT),
        );
    }
    let values = if after.is_empty() { &before } else { &after };
    curve(
        ui,
        values,
        plot.width(),
        &at,
        Stroke::new(2.0_f32, theme::SERIES),
    );

    let Some(pointer) = response.hover_pos() else {
        return;
    };
    let across = ((pointer.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
    let index = (across * (count.max(1) - 1) as f32).round() as usize;
    let line = Stroke::new(1.0_f32, theme::LINE);
    let x = at(index, scale.range.0).x;
    ui.painter().vline(x, plot.y_range(), line);
    let both = [
        (&before, theme::CONTEXT, changed || after.is_empty()),
        (&after, theme::SERIES, true),
    ];
    for (values, color, shown) in both {
        if let Some(value) = values.get(index).copied().flatten().filter(|_| shown) {
            let center = at(index, value);
            ui.painter().circle_filled(center, 6.0, theme::PAGE);
            ui.painter().circle_filled(center, 4.0, color);
        }
    }
    let item = |value: Option<&'_ Value>| match value {
        Some(Value::Series(items)) => items.get(index).cloned(),
        _ => None,
    };
    let (before, after) = (item(pair.before), item(pair.after));
    response.on_hover_ui_at_pointer(|ui| {
        let pair = Pair {
            before: before.as_ref(),
            after: after.as_ref(),
            compared: pair.compared,
        };
        readout(ui, &format!("Position {index}"), inner, pair);
    });
}
