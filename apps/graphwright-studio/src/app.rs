//! Application state and the frame around the three panels.

use crate::{
    canvas::Canvas,
    document::{Change, Document, Run},
    inspector,
    layout::{self, Item},
    navigator::{self, Navigator},
    results::{self, Disclosure, Results},
    theme,
};
use eframe::egui::{self, RichText, Ui, Vec2};
use graphwright::{ModuleId, NodeId};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Size of the first picture of a model. Labels stay readable when it is fitted.
const OVERVIEW: Vec2 = egui::vec2(1200.0, 900.0);
/// Expanding everything beyond this is no longer a useful picture.
const EXPAND_ALL_LIMIT: usize = 1500;

pub enum Action {
    Select(Item),
    Deselect,
    Back,
    Toggle(ModuleId),
    Overview,
    ExpandAll,
    CollapseAll,
    OnlyRelated(bool),
    ShowBaseline(bool),
    Swap,
    Open(Vec<PathBuf>),
    Show(Tab),
    ToggleResult(egui::Id),
    SortResult(egui::Id, egui::Id),
    OpenResults(bool),
}

/// What the middle of the window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Map,
    Results,
}

/// The selection and everything connected to it.
#[derive(Default)]
pub struct Trace {
    pub selected: BTreeSet<NodeId>,
    pub upstream: BTreeSet<NodeId>,
    pub downstream: BTreeSet<NodeId>,
}

/// What the panels draw from. They report changes as actions.
pub struct View<'a> {
    pub document: &'a Document,
    pub run: &'a Run,
    pub showing_baseline: bool,
    pub expanded: &'a BTreeSet<ModuleId>,
    pub selected: Option<&'a Item>,
    pub trace: &'a Trace,
    pub only_related: bool,
    pub can_go_back: bool,
    pub tab: Tab,
    pub disclosure: &'a Disclosure,
}

impl View<'_> {
    pub fn change(&self, id: &NodeId) -> Option<Change> {
        self.document.change(id)
    }
}

#[derive(Default)]
pub struct Studio {
    document: Option<Document>,
    showing_baseline: bool,
    expanded: BTreeSet<ModuleId>,
    selected: Option<Item>,
    history: Vec<Option<Item>>,
    trace: Trace,
    only_related: bool,
    navigator: Navigator,
    canvas: Canvas,
    tab: Tab,
    results: Results,
    disclosure: Disclosure,
    error: Option<String>,
    paths: [String; 2],
}

impl Studio {
    pub fn open(paths: &[PathBuf]) -> Self {
        let mut studio = Self::default();
        if !paths.is_empty() {
            studio.load(paths);
        }
        studio
    }

    fn load(&mut self, paths: &[PathBuf]) {
        self.error = None;
        let runs: Result<Vec<_>, _> = paths.iter().take(2).map(|path| Run::open(path)).collect();
        let mut runs = match runs {
            Ok(runs) => runs.into_iter(),
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        match (runs.next(), runs.next()) {
            (Some(baseline), Some(candidate)) => self.compare(baseline, candidate),
            (Some(run), None) => self.show_document(Document::single(run)),
            _ => {}
        }
    }

    fn compare(&mut self, baseline: Run, candidate: Run) {
        let (document, error) = Document::compare(baseline, candidate);
        self.error = error;
        self.show_document(document);
    }

    pub fn show_document(&mut self, document: Document) {
        self.expanded = layout::overview(&document.run.graph, OVERVIEW);
        self.navigator = Navigator::default();
        self.results = Results::default();
        self.disclosure = Disclosure::new(&document.run);
        self.selected = None;
        self.history.clear();
        self.showing_baseline = false;
        self.only_related = false;
        self.document = Some(document);
        self.retrace();
        self.canvas.fit();
    }

    fn run(&self) -> Option<&Run> {
        Some(self.document.as_ref()?.shown(self.showing_baseline))
    }

    /// Recompute what is connected to the selection, then the picture.
    fn retrace(&mut self) {
        let Some(run) = self.run() else {
            return;
        };
        let selected = match &self.selected {
            Some(Item::Node(id)) => BTreeSet::from([id.clone()]),
            Some(Item::Module(id)) => navigator::nodes_in(run, id),
            None => BTreeSet::new(),
        };
        self.trace = Trace {
            upstream: run.upstream(&selected),
            downstream: run.downstream(&selected),
            selected,
        };
        self.arrange();
    }

    fn arrange(&mut self) {
        let related = (self.only_related && self.selected.is_some()).then(|| {
            let trace = &self.trace;
            let parts = [&trace.selected, &trace.upstream, &trace.downstream];
            parts.into_iter().flatten().cloned().collect()
        });
        let Some(run) = self.run() else {
            return;
        };
        let layout = layout::layout(&run.graph, &self.expanded, related.as_ref());
        self.canvas.replace(layout, self.selected.as_ref());
    }

    fn select(&mut self, item: Option<Item>) {
        let Some(document) = &self.document else {
            return;
        };
        // A removed or added item exists in only one of the two models.
        let exists = |run: &Run| match &item {
            Some(Item::Node(id)) => run.graph.nodes.contains_key(id),
            Some(Item::Module(id)) => run.graph.modules.contains_key(id),
            None => true,
        };
        if !self.run().is_some_and(exists) {
            if !exists(document.shown(!self.showing_baseline)) {
                return;
            }
            self.showing_baseline = !self.showing_baseline;
        }
        let Some(run) = self.run() else {
            return;
        };
        let mut parent = match &item {
            Some(Item::Node(id)) => Some(&run.graph.nodes[id].module),
            Some(Item::Module(id)) => run.graph.modules[id].parent.as_ref(),
            None => None,
        };
        let mut enclosing = BTreeSet::new();
        while let Some(id) = parent.filter(|id| enclosing.insert((*id).clone())) {
            parent = run.graph.modules.get(id).and_then(|m| m.parent.as_ref());
        }
        // A result that is a table cell shows without opening its row.
        let cell = match &item {
            Some(Item::Node(id)) => {
                let module = &run.graph.nodes[id].module;
                results::in_table(run, module, id).then(|| module.clone())
            }
            _ => None,
        };
        self.disclosure
            .reveal(enclosing.iter().filter(|id| Some(*id) != cell.as_ref()));
        self.expanded.extend(enclosing);
        self.selected = item;
        self.retrace();
        if let Some(item) = &self.selected {
            self.canvas.reveal(item);
            self.navigator.reveal();
            self.results.reveal();
        }
    }

    pub fn apply(&mut self, action: Action) {
        match action {
            Action::Select(item) => {
                if self.selected.as_ref() != Some(&item) {
                    self.history.push(self.selected.clone());
                    self.select(Some(item));
                }
            }
            Action::Deselect => {
                if self.selected.is_some() {
                    self.history.push(self.selected.clone());
                    self.select(None);
                }
            }
            Action::Back => {
                if let Some(item) = self.history.pop() {
                    self.select(item);
                }
            }
            Action::Toggle(id) => {
                if !self.expanded.remove(&id) {
                    self.expanded.insert(id.clone());
                }
                self.canvas.anchor(&Item::Module(id));
                self.arrange();
            }
            Action::Overview => {
                if let Some(run) = self.run() {
                    self.expanded = layout::overview(&run.graph, OVERVIEW);
                }
                self.only_related = false;
                self.arrange();
                self.canvas.fit();
            }
            Action::ExpandAll => {
                if let Some(run) = self.run() {
                    self.expanded = run.graph.modules.keys().cloned().collect();
                }
                self.arrange();
                self.canvas.fit();
            }
            Action::CollapseAll => {
                self.expanded.clear();
                self.arrange();
                self.canvas.fit();
            }
            Action::OnlyRelated(only) => {
                self.only_related = only;
                self.arrange();
                self.canvas.fit();
            }
            Action::ShowBaseline(baseline) => {
                self.showing_baseline = baseline;
                let selected = self.selected.take();
                let kept = selected.filter(|item| {
                    self.run().is_some_and(|run| match item {
                        Item::Node(id) => run.graph.nodes.contains_key(id),
                        Item::Module(id) => run.graph.modules.contains_key(id),
                    })
                });
                self.selected = kept;
                self.retrace();
            }
            Action::Swap => {
                if let Some(document) = self.document.take() {
                    match document.difference {
                        Some(difference) => {
                            self.error = None;
                            self.compare(document.run, difference.baseline);
                        }
                        None => self.document = Some(document),
                    }
                }
            }
            Action::Open(paths) => self.load(&paths),
            Action::Show(tab) => {
                self.tab = tab;
                if self.selected.is_some() {
                    self.results.reveal();
                }
            }
            Action::ToggleResult(id) => self.disclosure.toggle(id),
            Action::SortResult(table, column) => self.disclosure.sort(table, column),
            Action::OpenResults(false) => self.disclosure.close_all(),
            Action::OpenResults(true) => {
                if let Some(document) = &self.document {
                    let run = document.shown(self.showing_baseline);
                    self.disclosure.open_all(run);
                }
            }
        }
    }

    /// Dropping one run onto another compares them.
    fn dropped(&mut self, paths: &[PathBuf]) {
        let alone = self
            .document
            .as_ref()
            .is_some_and(|document| document.difference.is_none());
        if let ([path], true) = (paths, alone) {
            match Run::open(path) {
                Ok(run) => {
                    self.error = None;
                    if let Some(document) = self.document.take() {
                        self.compare(document.run, run);
                    }
                }
                Err(error) => self.error = Some(error),
            }
        } else {
            self.load(paths);
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let dropped: Vec<_> = ui.input(|input| {
            let files = input.raw.dropped_files.iter();
            files.filter_map(|file| file.path.clone()).collect()
        });
        if !dropped.is_empty() {
            self.dropped(&dropped);
        }
        let mut actions = Vec::new();
        if ui.input(|input| input.modifiers.alt && input.key_pressed(egui::Key::ArrowLeft)) {
            actions.push(Action::Back);
        }
        egui::Panel::top("toolbar")
            .frame(egui::Frame::new().fill(theme::SURFACE).inner_margin(10))
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Graphwright Studio").strong().size(16.0));
                    ui.add_space(8.0);
                    if self.document.is_some() {
                        for (tab, name) in [(Tab::Map, "Map"), (Tab::Results, "Results")] {
                            if ui.selectable_label(self.tab == tab, name).clicked() {
                                actions.push(Action::Show(tab));
                            }
                        }
                        ui.separator();
                    }
                    self.open_menu(ui, &mut actions);
                    self.title(ui, &mut actions);
                });
                if let Some(error) = &self.error {
                    ui.colored_label(theme::FAILED, error);
                }
            });
        let page = egui::Frame::new().fill(theme::PAGE);
        if let Some(document) = &self.document {
            let view = View {
                document,
                run: document.shown(self.showing_baseline),
                showing_baseline: self.showing_baseline,
                expanded: &self.expanded,
                selected: self.selected.as_ref(),
                trace: &self.trace,
                only_related: self.only_related,
                can_go_back: !self.history.is_empty(),
                tab: self.tab,
                disclosure: &self.disclosure,
            };
            let side = egui::Frame::new().fill(theme::SURFACE).inner_margin(12);
            egui::Panel::left("navigator")
                .default_size(290.0)
                .size_range(220.0..=520.0)
                .frame(side)
                .show_inside(ui, |ui| self.navigator.show(ui, &view, &mut actions));
            egui::Panel::right("inspector")
                .default_size(370.0)
                .size_range(300.0..=640.0)
                .frame(side)
                .show_inside(ui, |ui| inspector::show(ui, &view, &mut actions));
            egui::CentralPanel::default()
                .frame(page)
                .show_inside(ui, |ui| match self.tab {
                    Tab::Map => self.canvas.show(ui, &view, &mut actions),
                    Tab::Results => self.results.show(ui, &view, &mut actions),
                });
        } else {
            egui::CentralPanel::default()
                .frame(page)
                .show_inside(ui, welcome);
        }
        if !actions.is_empty() {
            for action in actions {
                self.apply(action);
            }
            ui.ctx().request_repaint();
        }
    }

    fn open_menu(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let config = egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let menu = egui::containers::menu::MenuButton::new("Open…").config(config);
        menu.ui(ui, |ui| {
            ui.set_min_width(420.0);
            let [run, other] = &mut self.paths;
            ui.label("Run, or the baseline of a comparison");
            ui.add(egui::TextEdit::singleline(run).desired_width(f32::INFINITY));
            ui.label("Run to compare with it (optional)");
            ui.add(egui::TextEdit::singleline(other).desired_width(f32::INFINITY));
            ui.weak("You can also drop files onto the window.");
            let ready = !run.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Open")).clicked() {
                let paths = [run, other].into_iter().map(|path| path.trim());
                let paths = paths.filter(|path| !path.is_empty());
                actions.push(Action::Open(
                    paths.map(|path| Path::new(path).to_owned()).collect(),
                ));
                ui.close();
            }
        });
    }

    fn title(&self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(document) = &self.document else {
            return;
        };
        let Some(difference) = &document.difference else {
            ui.weak(&document.run.name);
            return;
        };
        ui.weak("Showing");
        for (baseline, name, role) in [
            (true, &difference.baseline.name, "baseline"),
            (false, &document.run.name, "candidate"),
        ] {
            let text = format!("{name} ({role})");
            if ui
                .selectable_label(self.showing_baseline == baseline, text)
                .clicked()
            {
                actions.push(Action::ShowBaseline(baseline));
            }
        }
        if ui.button("Swap").clicked() {
            actions.push(Action::Swap);
        }
    }

    #[cfg(test)]
    pub fn document(&self) -> Option<&Document> {
        self.document.as_ref()
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<&Item> {
        self.selected.as_ref()
    }

    #[cfg(test)]
    pub fn shown_graph(&self) -> &graphwright::graph::Description {
        &self.run().expect("a document is open").graph
    }

    #[cfg(test)]
    pub fn canvas(&self) -> &Canvas {
        &self.canvas
    }
}

pub fn can_expand_all(run: &Run) -> bool {
    run.graph.nodes.len() <= EXPAND_ALL_LIMIT
}

fn welcome(ui: &mut Ui) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        ui.heading("Open a saved run");
        ui.add_space(6.0);
        ui.label("Drop a run here to explore the model. Drop two to see what changed.");
        ui.weak("Save one with write_json(execution.archive(), file).");
    });
}

impl eframe::App for Studio {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}
