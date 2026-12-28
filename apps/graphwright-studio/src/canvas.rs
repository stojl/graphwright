//! The model map. Dependencies flow from left to right.

use crate::{
    app::{Action, View, can_expand_all},
    document::{self, Change, Shown},
    layout::{BOX, Edge, HEADER, Item, Layout, Placed},
    navigator, theme,
};
use eframe::egui::{
    self, Align2, Color32, FontId, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
    epaint::CubicBezierShape,
    pos2,
    text::{LayoutJob, TextWrapping},
    vec2,
};
use graphwright::{NodeId, engine::Outcome};
use std::collections::{BTreeMap, BTreeSet};

const ZOOM: std::ops::RangeInclusive<f32> = 0.04..=2.5;
const MARGIN: f32 = 36.0;
/// Text smaller than this is left out.
const LEGIBLE: f32 = 5.5;

pub struct Canvas {
    layout: Option<Layout>,
    /// Derived from the layout, the runs and the selection.
    marks: Option<Marks>,
    pan: Vec2,
    zoom: f32,
    fit: bool,
    /// Keep this item where it is on screen when the layout changes.
    anchor: Option<(Item, Pos2)>,
    reveal: Option<Item>,
    area: Rect,
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            layout: None,
            marks: None,
            pan: Vec2::ZERO,
            zoom: 1.0,
            fit: true,
            anchor: None,
            reveal: None,
            area: Rect::ZERO,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Plain,
    Selected,
    Upstream,
    Downstream,
    Unrelated,
}

impl Role {
    fn color(self) -> Color32 {
        match self {
            Self::Selected => theme::ACCENT,
            Self::Upstream => theme::UPSTREAM,
            Self::Downstream => theme::DOWNSTREAM,
            Self::Plain | Self::Unrelated => theme::LINE,
        }
    }
}

/// What a box says about the nodes it shows.
#[derive(Default)]
struct Contents {
    nodes: usize,
    changed: usize,
    failed: usize,
    role: Option<Role>,
}

struct Marks {
    boxes: Vec<Contents>,
    edges: Vec<EdgeMark>,
}

struct EdgeMark {
    role: Role,
    /// The run read at least one of the dependencies.
    used: bool,
}

impl Canvas {
    pub fn fit(&mut self) {
        self.fit = true;
        self.anchor = None;
        self.reveal = None;
    }

    pub fn anchor(&mut self, item: &Item) {
        if let Some(layout) = &self.layout
            && let Some(at) = layout.position(item)
        {
            self.anchor = Some((item.clone(), layout.boxes[at].rect.min));
        }
    }

    pub fn reveal(&mut self, item: &Item) {
        self.reveal = Some(item.clone());
    }

    pub fn replace(&mut self, layout: Layout, keep: Option<&Item>) {
        if self.anchor.is_none()
            && let Some(item) = keep
        {
            self.anchor(item);
        }
        if let Some((item, old)) = self.anchor.take()
            && let Some(at) = layout.position(&item)
        {
            self.pan += (old - layout.boxes[at].rect.min) * self.zoom;
        }
        self.layout = Some(layout);
        self.marks = None;
    }

    pub fn show(&mut self, ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
        toolbar(ui, view, self, actions);
        let (area, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        self.area = area;
        if std::mem::take(&mut self.fit)
            && let Some(layout) = &self.layout
        {
            let size = layout.bounds().size();
            let room = area.size() - Vec2::splat(2.0 * MARGIN);
            let scale = (room.x / size.x).min(room.y / size.y);
            self.zoom = scale.clamp(*ZOOM.start(), 1.0);
            self.pan = (area.size() - size * self.zoom) / 2.0;
        }
        if response.dragged() {
            self.pan += response.drag_delta();
        }
        if response.contains_pointer() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta(), i.zoom_delta()));
            self.pan += scroll;
            if let Some(pointer) = response.hover_pos() {
                self.zoom_by(pinch, pointer - area.min);
            }
        }
        let Some(layout) = &self.layout else {
            return;
        };
        if let Some(item) = self.reveal.take()
            && let Some(at) = layout.position(&item)
        {
            let rect = layout.boxes[at].rect;
            let on_screen = Rect::from_min_size(
                area.min + self.pan + rect.min.to_vec2() * self.zoom,
                rect.size() * self.zoom,
            );
            if !area.shrink(20.0).contains_rect(on_screen) {
                // Large modules show their start instead of their middle.
                let size = on_screen
                    .size()
                    .min(area.size() - Vec2::splat(2.0 * MARGIN));
                let target = area.center() - size / 2.0;
                self.pan += target - on_screen.min;
            }
        }

        let scene = Scene {
            view,
            layout,
            painter: ui.painter_at(area),
            origin: area.min + self.pan,
            zoom: self.zoom,
            area,
            marks: self.marks.get_or_insert_with(|| marks(view, layout)),
        };
        let hovered = response
            .hover_pos()
            .and_then(|pointer| scene.hit(pointer))
            .filter(|&at| at != 0);
        scene.draw(hovered);
        legend(ui, area, view);

        let Some(at) = hovered else {
            if response.clicked() {
                actions.push(Action::Deselect);
            }
            return;
        };
        let placed = &layout.boxes[at];
        let on_sign = response
            .interact_pointer_pos()
            .is_some_and(|pointer| scene.sign(placed).contains(pointer));
        match &placed.item {
            Item::Module(id) if on_sign && response.clicked() => {
                actions.push(Action::Toggle(id.clone()));
            }
            Item::Module(id) if response.double_clicked() => {
                actions.push(Action::Toggle(id.clone()));
            }
            item if response.clicked() => actions.push(Action::Select(item.clone())),
            _ => {}
        }
        response.on_hover_ui_at_pointer(|ui| {
            ui.set_max_width(360.0);
            hover(ui, view, &placed.item);
        });
    }

    fn zoom_by(&mut self, factor: f32, around: Vec2) {
        let zoom = (self.zoom * factor).clamp(*ZOOM.start(), *ZOOM.end());
        self.pan = around - (around - self.pan) * (zoom / self.zoom);
        self.zoom = zoom;
    }

    #[cfg(test)]
    pub fn layout(&self) -> &Layout {
        self.layout.as_ref().expect("a document is open")
    }

    #[cfg(test)]
    pub fn center_on_screen(&self, item: &Item) -> Pos2 {
        let layout = self.layout();
        let at = layout.position(item).expect("item is shown");
        self.area.min + self.pan + layout.boxes[at].rect.center().to_vec2() * self.zoom
    }
}

fn toolbar(ui: &mut Ui, view: &View, canvas: &mut Canvas, actions: &mut Vec<Action>) {
    let frame = egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 6));
    frame.show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Overview").clicked() {
                actions.push(Action::Overview);
            }
            let expand = ui.add_enabled(can_expand_all(view.run), egui::Button::new("Expand all"));
            if expand
                .on_disabled_hover_text("This model is too large to show at once.")
                .clicked()
            {
                actions.push(Action::ExpandAll);
            }
            if ui.button("Collapse all").clicked() {
                actions.push(Action::CollapseAll);
            }
            ui.separator();
            let middle = canvas.area.size() / 2.0;
            if ui.button("−").on_hover_text("Zoom out").clicked() {
                canvas.zoom_by(0.8, middle);
            }
            if ui.button("+").on_hover_text("Zoom in").clicked() {
                canvas.zoom_by(1.25, middle);
            }
            if ui.button("Fit").clicked() {
                canvas.fit();
            }
            ui.separator();
            let mut only = view.only_related;
            let toggle = egui::Checkbox::new(&mut only, "Only what's connected");
            if ui
                .add_enabled(view.selected.is_some() || view.only_related, toggle)
                .on_disabled_hover_text("Select something first.")
                .changed()
            {
                actions.push(Action::OnlyRelated(only));
            }
        });
    });
}

fn legend(ui: &Ui, area: Rect, view: &View) {
    let mut entries = Vec::new();
    if view.selected.is_some() {
        entries.push((theme::UPSTREAM, "feeds the selection"));
        entries.push((theme::DOWNSTREAM, "depends on the selection"));
    } else {
        entries.push((theme::ACCENT, "parameter"));
    }
    if view.document.difference.is_some() {
        entries.push((theme::CHANGED, "changed"));
    }
    let painter = ui.painter_at(area);
    let mut at = area.left_bottom() + vec2(16.0, -18.0);
    for (color, text) in entries {
        painter.circle_filled(at, 4.0, color);
        let font = FontId::proportional(12.0);
        let drawn = painter.text(
            at + vec2(10.0, 0.0),
            Align2::LEFT_CENTER,
            text,
            font,
            theme::MUTED,
        );
        at.x = drawn.right() + 22.0;
    }
    if view.run.snapshot.is_some() {
        let ends = [at - vec2(4.0, 0.0), at + vec2(18.0, 0.0)];
        let stroke = Stroke::new(1.5_f32, theme::MUTED);
        painter.extend(Shape::dashed_line(&ends, stroke, 4.0, 4.0));
        painter.text(
            at + vec2(24.0, 0.0),
            Align2::LEFT_CENTER,
            "not read in this run",
            FontId::proportional(12.0),
            theme::MUTED,
        );
    }
}

fn hover(ui: &mut Ui, view: &View, item: &Item) {
    ui.strong(navigator::name(view, item, true));
    match item {
        Item::Node(id) => {
            if let Some(node) = view.run.node(id)
                && !description(node).is_empty()
            {
                ui.label(description(node));
            }
            ui.label(value_line(view, id));
        }
        Item::Module(id) => {
            if let Some(module) = view.run.graph.modules.get(id)
                && !module.description.is_empty()
            {
                ui.label(&module.description);
            }
            ui.weak("Double-click to open or close.");
        }
    }
}

pub fn description(node: &graphwright::graph::NodeDescription) -> &str {
    node.param
        .as_ref()
        .map(|param| param.description.as_str())
        .filter(|text| !text.is_empty())
        .unwrap_or(&node.description)
}

/// The value of a node, with the baseline's when it changed.
pub fn value_line(view: &View, id: &NodeId) -> String {
    let text = |shown: Shown| match shown {
        Shown::Value(value) => document::brief(value),
        Shown::Published(_, value) => value.to_string(),
        Shown::Default(value) => format!("{} (default)", document::brief(value)),
        Shown::Missing(reason) => reason.to_owned(),
    };
    let Some(difference) = &view.document.difference else {
        return text(view.run.value(id));
    };
    match difference.changes.get(id) {
        None => text(view.run.value(id)),
        Some(change @ (Change::Added | Change::Removed)) => {
            format!("{} ({})", text(view.run.value(id)), change.describe())
        }
        Some(change) => {
            let before = text(difference.baseline.value(id));
            let after = text(view.document.run.value(id));
            if before == after {
                format!("{after} ({})", change.describe())
            } else {
                format!("{before} ➡ {after}")
            }
        }
    }
}

fn marks(view: &View, layout: &Layout) -> Marks {
    let mut contents: Vec<Contents> = Vec::new();
    contents.resize_with(layout.boxes.len(), Contents::default);
    let trace = view.trace;
    let count = |id: &NodeId, contents: &mut Contents| {
        contents.nodes += 1;
        contents.changed += usize::from(view.change(id).is_some());
        let outcome = view.run.record(id).map(|record| record.outcome);
        let failed = matches!(
            outcome,
            Some(Outcome::Failed | Outcome::Blocked | Outcome::MissingParam)
        );
        contents.failed += usize::from(failed);
        let role = if trace.selected.contains(id) {
            Role::Selected
        } else if trace.upstream.contains(id) {
            Role::Upstream
        } else if trace.downstream.contains(id) {
            Role::Downstream
        } else {
            return;
        };
        // A closed module that holds both sides takes the first one found.
        if contents.role != Some(Role::Selected) {
            contents.role = match (contents.role, role) {
                (_, Role::Selected) | (None, _) => Some(role),
                (current, _) => current,
            };
        }
    };
    for (id, &at) in &layout.shown_by {
        count(id, &mut contents[at]);
    }
    let edges = layout.edges.iter().map(|edge| {
        let reached = |set: &BTreeSet<NodeId>, id| set.contains(id) || trace.selected.contains(id);
        let mut links = edge.links.iter();
        let role = if links
            .clone()
            .any(|(from, to)| trace.upstream.contains(from) && reached(&trace.upstream, to))
        {
            Role::Upstream
        } else if links
            .clone()
            .any(|(from, to)| trace.downstream.contains(to) && reached(&trace.downstream, from))
        {
            Role::Downstream
        } else {
            Role::Plain
        };
        let used = links.any(|(from, to)| view.run.used(from, to) != Some(false));
        EdgeMark { role, used }
    });
    Marks {
        edges: edges.collect(),
        boxes: contents,
    }
}

struct Scene<'a> {
    view: &'a View<'a>,
    layout: &'a Layout,
    painter: Painter,
    origin: Pos2,
    zoom: f32,
    area: Rect,
    marks: &'a Marks,
}

impl Scene<'_> {
    fn point(&self, point: Pos2) -> Pos2 {
        self.origin + point.to_vec2() * self.zoom
    }

    fn rect(&self, rect: Rect) -> Rect {
        Rect::from_min_max(self.point(rect.min), self.point(rect.max))
    }

    fn hit(&self, pointer: Pos2) -> Option<usize> {
        let boxes = self.layout.boxes.iter().enumerate().rev();
        boxes
            .filter(|(_, placed)| self.rect(placed.rect).contains(pointer))
            .map(|(at, _)| at)
            .next()
    }

    /// The area that opens or closes a module.
    fn sign(&self, placed: &Placed) -> Rect {
        let height = if placed.open { HEADER } else { BOX.y };
        let corner = placed.rect.right_top() + vec2(-HEADER, 0.0);
        self.rect(Rect::from_min_size(corner, vec2(HEADER, height)))
    }

    fn role(&self, at: usize) -> Role {
        if self.view.selected.is_none() {
            return Role::Plain;
        }
        self.marks.boxes[at].role.unwrap_or(Role::Unrelated)
    }

    fn draw(&self, hovered: Option<usize>) {
        for (at, placed) in self.layout.boxes.iter().enumerate().skip(1) {
            if placed.open && self.rect(placed.rect).intersects(self.area) {
                self.open_module(placed, hovered == Some(at));
            }
        }
        // Draw highlighted lines last so that others do not cover them.
        let mut lines: BTreeMap<bool, Vec<(&Edge, Stroke, bool)>> = BTreeMap::new();
        for (edge, mark) in self.layout.edges.iter().zip(&self.marks.edges) {
            let touched = hovered.is_some_and(|at| at == edge.from || at == edge.to);
            let (stroke, marked) = self.line(mark.role, touched);
            let line = (edge, stroke, mark.used);
            lines.entry(marked).or_default().push(line);
        }
        for (edge, stroke, used) in lines.into_values().flatten() {
            self.edge(edge, stroke, used);
        }
        for (at, placed) in self.layout.boxes.iter().enumerate() {
            if !placed.open && self.rect(placed.rect).intersects(self.area) {
                self.closed(at, placed, hovered == Some(at));
            }
        }
    }

    /// The stroke of a line, and whether it stands out.
    fn line(&self, role: Role, touched: bool) -> (Stroke, bool) {
        let width = (1.4 * self.zoom).clamp(0.6, 2.0);
        let color = match role {
            Role::Upstream | Role::Downstream => role.color(),
            _ if touched => theme::TEXT,
            _ if self.view.selected.is_some() => theme::LINE.gamma_multiply(0.45),
            _ => theme::LINE,
        };
        let marked = touched || matches!(role, Role::Upstream | Role::Downstream);
        let width = if marked { width * 1.5 } else { width };
        (Stroke::new(width, color), marked)
    }

    fn edge(&self, edge: &Edge, stroke: Stroke, used: bool) {
        let points: Vec<_> = edge.path.iter().map(|&point| self.point(point)).collect();
        if !Rect::from_points(&points)
            .expand(40.0)
            .intersects(self.area)
        {
            return;
        }
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let reach = if b.x > a.x {
                (b.x - a.x) * 0.5
            } else {
                60.0 * self.zoom
            };
            let curve = CubicBezierShape::from_points_stroke(
                [a, a + vec2(reach, 0.0), b - vec2(reach, 0.0), b],
                false,
                Color32::TRANSPARENT,
                stroke,
            );
            if used {
                self.painter.add(curve);
            } else {
                // Declared, but not read by this run.
                let points = curve.flatten(Some(0.5));
                let dash = 5.0 * self.zoom.max(0.5);
                self.painter
                    .extend(Shape::dashed_line(&points, stroke, dash, dash));
            }
        }
        if self.zoom > 0.3
            && let Some(&tip) = points.last()
        {
            let size = 6.0 * self.zoom;
            let back = tip - vec2(size, 0.0);
            self.painter.add(Shape::convex_polygon(
                vec![
                    tip,
                    back + vec2(0.0, size * 0.6),
                    back - vec2(0.0, size * 0.6),
                ],
                stroke.color,
                Stroke::NONE,
            ));
        }
    }

    fn open_module(&self, placed: &Placed, hovered: bool) {
        let rect = self.rect(placed.rect);
        let selected = self.view.selected == Some(&placed.item);
        let color = match (selected, hovered) {
            (true, _) => theme::ACCENT,
            (_, true) => theme::MUTED,
            _ => theme::LINE.gamma_multiply(0.7),
        };
        self.painter.rect(
            rect,
            8.0 * self.zoom,
            theme::SURFACE.gamma_multiply(0.55),
            Stroke::new(1.0_f32, color),
            StrokeKind::Inside,
        );
        let top = rect.min + vec2(12.0, 8.0) * self.zoom;
        let width = rect.width() - (HEADER + 12.0) * self.zoom;
        let name = navigator::name(self.view, &placed.item, false);
        self.text(top, width, &name, 13.0, theme::MUTED);
        self.toggle_sign(placed);
    }

    fn toggle_sign(&self, placed: &Placed) {
        let size = 15.0 * self.zoom;
        if size >= LEGIBLE {
            self.painter.text(
                self.sign(placed).center(),
                Align2::CENTER_CENTER,
                if placed.open { "−" } else { "+" },
                FontId::proportional(size),
                theme::MUTED,
            );
        }
    }

    fn closed(&self, at: usize, placed: &Placed, hovered: bool) {
        let rect = self.rect(placed.rect);
        let contents = &self.marks.boxes[at];
        let role = self.role(at);
        let faded = role == Role::Unrelated && !hovered;
        let fade = |color: Color32| {
            if faded {
                color.gamma_multiply(0.4)
            } else {
                color
            }
        };
        let border = match role {
            Role::Plain | Role::Unrelated if contents.failed > 0 => theme::FAILED,
            Role::Plain | Role::Unrelated if contents.changed > 0 => theme::CHANGED,
            Role::Plain | Role::Unrelated if hovered => theme::MUTED,
            role => role.color(),
        };
        let width = if role == Role::Selected {
            2.0_f32
        } else {
            1.0_f32
        };
        let round = 6.0 * self.zoom;
        let stroke = Stroke::new(width, fade(border));
        let is_module = matches!(placed.item, Item::Module(_));
        if is_module {
            // A second edge behind the box suggests that it holds more.
            let behind = rect.translate(Vec2::splat(4.0 * self.zoom));
            self.painter.rect(
                behind,
                round,
                theme::SURFACE,
                Stroke::new(1.0_f32, fade(theme::LINE)),
                StrokeKind::Inside,
            );
        }
        self.painter
            .rect(rect, round, theme::PAGE, Stroke::NONE, StrokeKind::Inside);
        self.painter
            .rect(rect, round, fade(theme::RAISED), stroke, StrokeKind::Inside);

        let left = rect.min + vec2(12.0, 6.0) * self.zoom;
        let second = left + vec2(0.0, 18.0 * self.zoom);
        let name = navigator::name(self.view, &placed.item, false);
        let room = (BOX.x - 20.0) * self.zoom;
        match &placed.item {
            Item::Node(id) => {
                let node = self.view.run.node(id);
                if node.is_some_and(|node| node.param.is_some() || node.constant) {
                    let stripe = Rect::from_min_size(
                        rect.min + vec2(4.0, 9.0) * self.zoom,
                        vec2(3.0, BOX.y - 18.0) * self.zoom,
                    );
                    self.painter
                        .rect_filled(stripe, 1.5 * self.zoom, fade(theme::ACCENT));
                }
                self.text(left, room, &name, 13.0, fade(theme::TEXT));
                let changed = self.view.change(id).map(theme::change);
                let color = match (contents.failed > 0, changed) {
                    (true, _) => theme::FAILED,
                    (_, Some(color)) => color,
                    _ => theme::MUTED,
                };
                self.text(second, room, &value_line(self.view, id), 11.5, fade(color));
            }
            Item::Module(id) => {
                let room = room - HEADER * self.zoom;
                self.text(left, room, &name, 13.0, fade(theme::TEXT));
                let members = self
                    .view
                    .run
                    .graph
                    .modules
                    .get(id)
                    .and_then(|module| module.members.as_ref())
                    .map_or(String::new(), |members| format!("{} × ", members.len()));
                let (note, color) = if contents.failed > 0 {
                    (format!("{} with problems", contents.failed), theme::FAILED)
                } else if contents.changed > 0 {
                    let text = format!("{} of {} changed", contents.changed, contents.nodes);
                    (text, theme::CHANGED)
                } else if members.is_empty() {
                    (format!("{} values", contents.nodes), theme::MUTED)
                } else {
                    let text = format!("{members}module, {} values", contents.nodes);
                    (text, theme::MUTED)
                };
                self.text(second, room, &note, 11.5, fade(color));
                self.toggle_sign(placed);
            }
        }
    }

    fn text(&self, at: Pos2, width: f32, text: &str, size: f32, color: Color32) {
        let size = size * self.zoom;
        if size < LEGIBLE {
            return;
        }
        let mut job = LayoutJob::simple_singleline(text.into(), FontId::proportional(size), color);
        job.wrap = TextWrapping::truncate_at_width(width.max(1.0));
        let galley = self.painter.layout_job(job);
        self.painter.galley(pos2(at.x, at.y), galley, color);
    }
}
