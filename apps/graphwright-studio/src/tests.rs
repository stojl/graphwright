use crate::{
    app::{Action, Studio},
    document::{self, Change, Document, Run, Shown},
    layout::{self, Item, Layout},
    theme,
};
use eframe::egui::{self, Event, Pos2, Rect, Vec2, pos2, vec2};
use graphwright::{
    Engine, NodeId, Result, Scenario, Targets, engine::Retention, graph::Description, module,
    persistence::write_json,
};
use serde_json::json;
use std::{collections::BTreeSet, path::PathBuf};

const WINDOW: Vec2 = vec2(1400.0, 900.0);

fn double(input: &f64) -> f64 {
    input * 2.0
}

fn add(a: &f64, b: &f64) -> f64 {
    a + b
}

fn sum(values: &[&f64]) -> f64 {
    values.iter().copied().sum()
}

fn at_most_ten(input: &f64) -> std::result::Result<f64, &'static str> {
    if *input > 10.0 {
        return Err("above ten");
    }
    Ok(*input)
}

module! {
    Branch(rate: f64, config size: f64) {
        pub param amount: f64 = size;
        pub node scaled: f64 = add(amount, rate);
    }
}

module! {
    #[graph(config_schema = "studio-branches@1")]
    Sample(config branches: Vec<String>) {
        pub module market {
            pub param base: f64 = 1.5;
            pub param unrelated: f64 = 7.0;
            pub try node rate: f64 = at_most_ten(base);
        }
        pub module branches = for name in branches {
            name.clone() => Branch(market.rate, name.len() as f64)
        };
        pub node total: f64 = sum(branches[*].scaled);
        pub node report: f64 = add(total, market.base);
        publish { total, report }
    }
}

module! {
    Nested() {
        pub param early: f64 = 1.0;
        pub param late: f64 = 2.0;
        pub module calc {
            pub node first: f64 = double(early);
            pub node second: f64 = add(first, late);
        }
        pub node total: f64 = add(calc.first, calc.second);
    }
}

// The two modules read each other's nodes, so closing them forms a cycle.
module! {
    Mutual() {
        pub module left {
            pub param start: f64 = 1.0;
            pub node end: f64 = double(right.middle);
        }
        pub module right {
            pub node middle: f64 = double(left.start);
        }
    }
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn run(engine: &Engine, scenario: &Scenario<Sample>, name: &str) -> Result<Run> {
    let targets = Targets::new().with(scenario.model().report);
    let run = engine.evaluate_with(scenario, targets, Default::default(), Retention::All)?;
    let snapshot = run.archive().clone();
    Ok(Run::new(
        name.into(),
        snapshot.graph.clone(),
        Some(snapshot),
    ))
}

/// A baseline, and a candidate with another base rate.
fn pair(base: f64) -> Result<Document> {
    let engine = Engine::new();
    let before = engine.create::<Sample>(names(&["a", "bb"]))?;
    let after = engine.edit(&before, |tx| tx.set(tx.model().market.base, base))?;
    let runs = (
        run(&engine, &before, "before")?,
        run(&engine, &after, "after")?,
    );
    Ok(compared(runs.0, runs.1))
}

fn compared(before: Run, after: Run) -> Document {
    let (document, error) = Document::compare(before, after);
    assert_eq!(error, None);
    document
}

fn id(graph: &Description, path: &str) -> NodeId {
    let id = graph.find(path);
    id.unwrap_or_else(|| panic!("no node {path}")).clone()
}

fn changes(document: &Document) -> Vec<(&str, Change)> {
    let difference = document.difference.as_ref().unwrap();
    let mut changes: Vec<_> = difference
        .changes
        .iter()
        .map(|(id, change)| {
            let node = document.run.node(id).or(difference.baseline.node(id));
            (node.unwrap().path.as_str(), *change)
        })
        .collect();
    changes.sort();
    changes
}

fn everything(graph: &Description) -> Layout {
    layout::layout(graph, &graph.modules.keys().cloned().collect(), None)
}

fn rect(layout: &Layout, item: &Item) -> Rect {
    layout.boxes[layout.position(item).unwrap()].rect
}

#[test]
fn dependencies_run_left_to_right_without_overlap() -> Result<()> {
    let branches: Vec<_> = (0..9).map(|index| format!("branch_{index}")).collect();
    let scenario = Engine::new().create::<Sample>(branches)?;
    let graph = scenario.graph().description();
    let layout = everything(graph);
    for (id, node) in &graph.nodes {
        for dependency in &node.dependencies {
            let from = rect(&layout, &Item::Node(dependency.clone()));
            let to = rect(&layout, &Item::Node(id.clone()));
            assert!(from.right() < to.left(), "{dependency} is not before {id}");
        }
    }
    let leaves: Vec<_> = layout.boxes.iter().filter(|placed| !placed.open).collect();
    for (index, a) in leaves.iter().enumerate() {
        for b in &leaves[index + 1..] {
            assert!(
                !a.rect.intersects(b.rect),
                "{:?} covers {:?}",
                a.item,
                b.item
            );
        }
    }
    for (id, module) in &graph.modules {
        if let Some(parent) = &module.parent {
            let outer = rect(&layout, &Item::Module(parent.clone()));
            let inner = rect(&layout, &Item::Module(id.clone()));
            assert!(outer.contains_rect(inner));
        }
    }
    Ok(())
}

#[test]
fn lines_avoid_the_boxes_they_do_not_belong_to() -> Result<()> {
    let sample = Engine::new().create::<Sample>(names(&["a", "bb"]))?;
    let nested = Engine::new().create::<Nested>(())?;
    let nested = nested.graph().description();
    for graph in [sample.graph().description(), nested] {
        let layout = everything(graph);
        for edge in &layout.edges {
            // Lanes cross columns in straight, level pieces between the bends.
            for lane in edge.path[1..edge.path.len() - 1].chunks(2) {
                let lane = Rect::from_two_pos(lane[0], lane[1]);
                for placed in layout.boxes.iter().filter(|placed| !placed.open) {
                    assert!(!placed.rect.intersects(lane), "{:?}", placed.item);
                }
            }
            assert!(edge.path.windows(2).all(|pair| pair[0].x < pair[1].x));
        }
    }
    let layout = everything(nested);
    let ends = (id(nested, "late"), id(nested, "calc.second"));
    let line = layout.edges.iter().find(|edge| edge.links[0] == ends);
    assert_eq!(line.unwrap().path.len(), 4, "passes beside calc.first");
    Ok(())
}

#[test]
fn closed_modules_stand_for_their_contents() -> Result<()> {
    let scenario = Engine::new().create::<Sample>(names(&["a", "bb"]))?;
    let graph = scenario.graph().description();
    let layout = layout::layout(graph, &BTreeSet::new(), None);
    let shown = |path: &str| layout.shown_by[&id(graph, path)];
    assert_eq!(shown("market.base"), shown("market.rate"));
    assert_eq!(shown("branches.a.scaled"), shown("branches.bb.amount"));
    let edge = |from, to| {
        let mut edges = layout.edges.iter();
        edges.find(|edge| (edge.from, edge.to) == (from, to))
    };
    let merged = edge(shown("market.rate"), shown("branches.a.scaled")).unwrap();
    assert_eq!(merged.links.len(), 2);
    assert!(edge(shown("branches.a.scaled"), shown("total")).is_some());
    Ok(())
}

#[test]
fn modules_that_read_each_other_can_be_closed() -> Result<()> {
    let scenario = Engine::new().create::<Mutual>(())?;
    let graph = scenario.graph().description();
    let closed = layout::layout(graph, &BTreeSet::new(), None);
    assert_eq!((closed.boxes.len(), closed.edges.len()), (3, 2));
    assert_eq!(everything(graph).edges.len(), 2);
    Ok(())
}

#[test]
fn the_layout_can_be_limited_to_related_nodes() -> Result<()> {
    let scenario = Engine::new().create::<Sample>(names(&["a", "bb"]))?;
    let graph = scenario.graph().description();
    let visible = BTreeSet::from([id(graph, "market.base"), id(graph, "market.rate")]);
    let expanded = graph.modules.keys().cloned().collect();
    let layout = layout::layout(graph, &expanded, Some(&visible));
    // The model, the market module and its two nodes.
    assert_eq!(layout.boxes.len(), 4);
    assert_eq!(layout.shown_by.len(), 2);
    Ok(())
}

#[test]
fn the_overview_stays_within_its_room() -> Result<()> {
    let room = vec2(1200.0, 900.0);
    let few = Engine::new().create::<Sample>(names(&["a", "bb"]))?;
    let graph = few.graph().description();
    assert_eq!(layout::overview(graph, room * 2.0).len(), 4);

    let many: Vec<_> = (0..200).map(|index| format!("branch_{index}")).collect();
    let many = Engine::new().create::<Sample>(many)?;
    let graph = many.graph().description();
    let expanded = layout::overview(graph, room);
    assert!(expanded.contains(graph.find_module("market").unwrap()));
    let size = layout::layout(graph, &expanded, None).bounds().size();
    assert!(size.x <= room.x && size.y <= room.y, "{size:?}");
    Ok(())
}

#[test]
fn an_edit_is_traced_to_its_source() -> Result<()> {
    let document = pair(2.5)?;
    assert_eq!(
        changes(&document),
        [
            ("branches.a.scaled", Change::Changed),
            ("branches.bb.scaled", Change::Changed),
            ("market.base", Change::Changed),
            ("market.rate", Change::Changed),
            ("report", Change::Changed),
            ("total", Change::Changed),
        ]
    );
    let graph = &document.run.graph;
    let report = id(graph, "report");
    assert_eq!(document.sources(&report), [id(graph, "market.base")].into());
    assert!(document.reasons(&report).is_empty());
    assert_eq!(document.run.value(&report), Shown::Value(&json!(10.5)));
    Ok(())
}

#[test]
fn unsaved_values_count_as_changed_only_if_recalculated() -> Result<()> {
    let engine = Engine::new();
    let before = engine.create::<Sample>(names(&["a"]))?;
    let after = engine.edit(&before, |tx| {
        let branch = tx.model().branches.get("a")?;
        tx.set(branch.amount, 4.0)
    })?;
    let evidence = |scenario, name| -> Result<Run> {
        let run = run(&engine, scenario, name)?;
        let snapshot = run.snapshot.unwrap().evidence_only();
        Ok(Run::new(name.into(), run.graph, Some(snapshot)))
    };
    let document = compared(evidence(&before, "before")?, evidence(&after, "after")?);
    assert_eq!(
        changes(&document),
        [
            ("branches.a.amount", Change::Unknown),
            ("branches.a.scaled", Change::Unknown),
            ("report", Change::Unknown),
            ("total", Change::Unknown),
        ]
    );
    Ok(())
}

#[test]
fn separately_created_models_match_by_key() -> Result<()> {
    let create = |branches: &[&str]| -> Result<Run> {
        let engine = Engine::new();
        run(&engine, &engine.create::<Sample>(names(branches))?, "run")
    };
    let document = compared(create(&["a", "bb"])?, create(&["a", "ccc"])?);
    assert!(document.difference.as_ref().unwrap().by_key);
    let changes = changes(&document);
    assert!(changes.contains(&("branches.bb.scaled", Change::Removed)));
    assert!(changes.contains(&("branches.ccc.scaled", Change::Added)));
    assert!(changes.iter().all(|(path, _)| !path.starts_with("market")));
    Ok(())
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn saved(name: &str, value: &impl serde::Serialize) -> Result<Scratch> {
    let file = format!("graphwright-studio-{}-{name}.json", std::process::id());
    let path = Scratch(std::env::temp_dir().join(file));
    write_json(value, std::fs::File::create(&path.0)?)?;
    Ok(path)
}

#[test]
fn files_open_as_a_run_or_a_description() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Sample>(names(&["a"]))?;
    let evaluated = run(&engine, &scenario, "run")?;
    let file = saved("run", evaluated.snapshot.as_ref().unwrap())?;
    assert!(Run::open(&file.0).unwrap().snapshot == evaluated.snapshot);

    let file = saved("graph", scenario.graph().description())?;
    let described = Run::open(&file.0).unwrap();
    assert!(described.snapshot.is_none());
    let base = id(&described.graph, "market.base");
    assert_eq!(described.value(&base), Shown::Default(&json!(1.5)));

    let file = saved("model", &engine.save(&scenario)?)?;
    let error = Run::open(&file.0).err().unwrap();
    assert!(error.contains("not a saved run"), "{error}");
    assert!(Run::open("missing.json".as_ref()).is_err());
    Ok(())
}

#[test]
fn unrelated_models_are_not_compared() -> Result<()> {
    let engine = Engine::new();
    let sample = run(&engine, &engine.create::<Sample>(names(&["a"]))?, "sample")?;
    let nested = engine.create::<Nested>(())?;
    let nested = engine.evaluate(&nested, nested.model().total)?;
    let snapshot = nested.archive().clone();
    let nested = Run::new("nested".into(), snapshot.graph.clone(), Some(snapshot));
    let (document, error) = Document::compare(sample, nested);
    assert!(error.unwrap().contains("cannot be compared"));
    assert!(document.difference.is_none() && document.run.name == "nested");
    Ok(())
}

#[test]
fn values_are_shortened_for_reading() {
    let brief = |value| document::brief(&value);
    assert_eq!(brief(json!(1234567)), "1,234,567");
    assert_eq!(brief(json!(-1234.5)), "-1,234.5");
    assert_eq!(brief(json!(0.035)), "0.035");
    assert_eq!(brief(json!(2.0)), "2");
    assert_eq!(brief(json!(100.0)), "100");
    assert_eq!(brief(json!(1.5e-9)), "1.5000e-9");
    assert_eq!(brief(json!([1, 2, 3, 4])), "list of 4");
    assert_eq!(brief(json!({"low": 1, "high": 2})), "high 2, low 1");
    let delta = |a, b| document::delta(&a, &b);
    assert_eq!(delta(json!(200.0), json!(250.0)).unwrap(), "+50 (+25.00%)");
    assert_eq!(delta(json!(-10), json!(-20)).unwrap(), "-10 (-100.00%)");
    assert_eq!(delta(json!(0), json!(3)).unwrap(), "+3");
    assert_eq!(delta(json!("a"), json!("b")), None);
    let (parts, total) = document::differences(
        &json!({"a": [1, 2], "b": 1}),
        &json!({"a": [1, 3, 4], "b": 1}),
    );
    assert_eq!(total, 2);
    let expected = [("a[1]", "2", "3"), ("a[2]", "absent", "4")];
    let expected = expected.map(|(a, b, c)| (a.to_owned(), b.to_owned(), c.to_owned()));
    assert_eq!(parts, expected);
}

struct Window {
    ctx: egui::Context,
    studio: Studio,
    time: f64,
}

impl Window {
    fn new(document: Document) -> Self {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut studio = Studio::default();
        studio.show_document(document);
        let mut window = Self {
            ctx,
            studio,
            time: 0.0,
        };
        window.frames();
        window
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.time += 0.5;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, WINDOW)),
            time: Some(self.time),
            events,
            ..Default::default()
        };
        self.ctx.run_ui(input, |ui| self.studio.show(ui))
    }

    fn frames(&mut self) -> egui::FullOutput {
        self.frame(Vec::new());
        self.frame(Vec::new())
    }

    fn click(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        self.frames();
    }

    fn click_text(&mut self, label: &str) {
        fn center(shape: &egui::Shape, label: &str) -> Option<Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| center(s, label)),
                _ => None,
            }
        }
        let pos = self
            .frames()
            .shapes
            .iter()
            .find_map(|s| center(&s.shape, label))
            .unwrap_or_else(|| panic!("missing label {label}"));
        self.click(pos);
    }

    /// All text on screen, one piece per line.
    fn text(&mut self) -> String {
        fn collect(shape: &egui::Shape, text: &mut String) {
            match shape {
                egui::Shape::Text(shape) => {
                    text.push_str(shape.galley.text());
                    text.push('\n');
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, text)),
                _ => {}
            }
        }
        let mut text = String::new();
        for shape in self.frames().shapes {
            collect(&shape.shape, &mut text);
        }
        text
    }

    fn select(&mut self, path: &str, baseline: bool) {
        self.studio.apply(Action::ShowBaseline(baseline));
        let graph = self.studio.shown_graph().clone();
        self.studio
            .apply(Action::Select(Item::Node(id(&graph, path))));
        self.frames();
    }
}

#[test]
fn clicking_the_map_explains_a_node() -> Result<()> {
    let mut window = Window::new(pair(2.5)?);
    let text = window.text();
    assert!(text.contains("Changed inputs") && text.contains("First calculations to differ"));
    let total = Item::Node(id(window.studio.shown_graph(), "total"));
    let center = window.studio.canvas().center_on_screen(&total);
    window.click(center);
    assert_eq!(window.studio.selected(), Some(&total));
    let text = window.text();
    assert!(text.contains("+2 (+33.33%)"), "{text}");
    assert!(text.contains("Model inputs that differ further back:"));
    window.studio.apply(Action::Back);
    assert_eq!(window.studio.selected(), None);
    Ok(())
}

#[test]
fn selecting_opens_enclosing_modules_and_can_hide_the_rest() -> Result<()> {
    let mut window = Window::new(pair(2.5)?);
    window.studio.apply(Action::CollapseAll);
    window.select("market.unrelated", false);
    let shown = |window: &Window| window.studio.canvas().layout().shown_by.len();
    let layout = window.studio.canvas().layout();
    let unrelated = Item::Node(id(window.studio.shown_graph(), "market.unrelated"));
    assert!(layout.position(&unrelated).is_some());
    assert_eq!(shown(&window), 9);
    window.studio.apply(Action::OnlyRelated(true));
    window.frames();
    assert_eq!(shown(&window), 1);
    Ok(())
}

#[test]
fn published_and_requested_filters_are_independent() -> Result<()> {
    let mut window = Window::new(pair(2.5)?);
    window.click_text("Published");
    assert!(window.text().contains("2 matches\n"));
    window.click_text("Requested");
    assert!(window.text().contains("1 match\n"));
    Ok(())
}

#[test]
fn typing_in_the_search_field_finds_nodes_in_closed_modules() -> Result<()> {
    let mut window = Window::new(pair(2.5)?);
    window.studio.apply(Action::CollapseAll);
    assert!(!window.text().contains("branches.bb.scaled"));
    window.click_text("Search names and paths");
    window.frame(vec![Event::Text("BB scal".into())]);
    let text = window.text();
    assert!(
        text.contains("1 match\n") && text.contains("branches.bb.scaled"),
        "{text}"
    );
    window.click_text("branches.bb.scaled");
    let found = Item::Node(id(window.studio.shown_graph(), "branches.bb.scaled"));
    assert_eq!(window.studio.selected(), Some(&found));
    Ok(())
}

#[test]
fn a_removed_node_is_shown_in_the_baseline() -> Result<()> {
    let engine = Engine::new();
    let before = engine.create::<Sample>(names(&["a", "bb"]))?;
    let after = engine.reconfigure(
        &before,
        |config| {
            config.pop();
            Ok(())
        },
        |_| Ok(()),
    )?;
    let document = compared(
        run(&engine, &before, "before")?,
        run(&engine, &after, "after")?,
    );
    let removed = Item::Node(id(before.graph().description(), "branches.bb.scaled"));
    let mut window = Window::new(document);
    window.studio.apply(Action::Select(removed.clone()));
    assert_eq!(window.studio.selected(), Some(&removed));
    assert!(window.text().contains("Removed in the candidate."));
    window.studio.apply(Action::ShowBaseline(false));
    assert_eq!(window.studio.selected(), None);
    Ok(())
}

#[test]
fn a_failure_is_explained_where_it_blocks() -> Result<()> {
    let mut window = Window::new(pair(20.0)?);
    assert!(window.text().contains("Problems start here"));
    window.select("report", false);
    let text = window.text();
    assert!(
        text.contains("Blocked by") && text.contains("market.rate"),
        "{text}"
    );
    window.select("market.rate", false);
    assert!(window.text().contains("above ten"));
    Ok(())
}

#[test]
fn a_description_opens_without_a_run() -> Result<()> {
    let scenario = Engine::new().create::<Sample>(names(&["a"]))?;
    let graph = scenario.graph().description().clone();
    let mut window = Window::new(Document::single(Run::new(
        "graph".into(),
        graph.into(),
        None,
    )));
    let text = window.text();
    assert!(
        text.contains("Published results") && !text.contains("Requested"),
        "{text}"
    );
    window.click(pos2(700.0, 860.0));
    window.select("market.base", false);
    assert!(window.text().contains("The model's default."));
    Ok(())
}

#[test]
fn studio_reads_a_published_series_without_a_domain_codec() -> Result<()> {
    #[derive(graphwright::Value, graphwright::Publish)]
    struct Flows(Vec<i64>);

    fn project() -> Flows {
        Flows(vec![12, 14])
    }
    module! {
        Forecast() {
            node flows: Flows = project();
            publish { flows }
        }
    }

    let engine = Engine::new();
    let scenario = engine.create::<Forecast>(())?;
    let run = engine.evaluate(&scenario, scenario.published())?;
    let file = saved("series", run.archive())?;
    let loaded = Run::open(&file.0).unwrap();
    let flows = id(&loaded.graph, "flows");
    assert_eq!(
        loaded.graph.modules[&loaded.graph.root].published,
        std::slice::from_ref(&flows)
    );
    assert!(matches!(loaded.value(&flows),
        Shown::Published(_, graphwright::PublishedValue::Series(items)) if items.len() == 2));
    Ok(())
}
