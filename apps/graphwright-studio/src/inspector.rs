//! Explains the selected item, or summarizes the run when nothing is selected.

use crate::{
    app::{Action, Tab, View},
    canvas,
    document::{self, Change, Run, Shown},
    layout::Item,
    navigator, results, theme,
};
use eframe::egui::{self, Color32, RichText, Ui};
use graphwright::{
    ModuleId, NodeId,
    audit::Report,
    engine::{NodeRecord, Outcome},
    graph::{Argument, NodeDescription},
};
use serde_json::Value as Json;
use std::{collections::BTreeSet, time::Duration};

/// Links listed before the rest are only counted.
const LISTED: usize = 60;
const RAW_LIMIT: usize = 20_000;

pub fn show(ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
    egui::ScrollArea::vertical()
        .id_salt(view.selected.map(|item| navigator::name(view, item, true)))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if view.selected.is_some() || view.can_go_back {
                ui.horizontal(|ui| {
                    let back = ui.add_enabled(view.can_go_back, egui::Button::new("Back"));
                    if back.on_hover_text("Alt+Left").clicked() {
                        actions.push(Action::Back);
                    }
                    if view.selected.is_some() && ui.button("Run summary").clicked() {
                        actions.push(Action::Deselect);
                    }
                });
                ui.add_space(4.0);
            }
            match view.selected {
                Some(Item::Node(id)) => node(ui, view, id, actions),
                Some(Item::Module(id)) => module(ui, view, id, actions),
                None => summary(ui, view, actions),
            }
        });
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).color(theme::MUTED).strong());
}

fn link(ui: &mut Ui, view: &View, item: &Item, full: bool, actions: &mut Vec<Action>) {
    let name = navigator::name(view, item, full);
    let response = ui.link(name);
    if response.clicked() {
        actions.push(Action::Select(item.clone()));
    }
    response.on_hover_text(navigator::name(view, item, true));
}

/// Nodes with their values, one per line.
fn list<'a>(
    ui: &mut Ui,
    view: &View,
    ids: impl IntoIterator<Item = &'a NodeId>,
    actions: &mut Vec<Action>,
) {
    let ids: Vec<_> = ids.into_iter().collect();
    for id in ids.iter().take(LISTED) {
        ui.horizontal_wrapped(|ui| {
            link(ui, view, &Item::Node((*id).clone()), true, actions);
            let changed = view.change(id).map_or(theme::MUTED, theme::change);
            ui.colored_label(changed, canvas::value_line(view, id));
        });
    }
    if ids.len() > LISTED {
        ui.weak(format!("and {} more", ids.len() - LISTED));
    }
}

fn published(ui: &mut Ui, view: &View, module: &ModuleId, actions: &mut Vec<Action>) {
    let Some(owner) = view.run.graph.modules.get(module) else {
        return;
    };
    if owner.published.is_empty() {
        return;
    }
    section(ui, "Published results");
    list(ui, view, &owner.published, actions);
    if view.tab == Tab::Map && ui.button("Browse results").clicked() {
        actions.push(Action::Show(Tab::Results));
    }
}

fn summary(ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
    let run = view.run;
    let root = Item::Module(run.graph.root.clone());
    ui.heading(navigator::name(view, &root, false));
    let params = run.graph.nodes.values().filter(|node| node.param.is_some());
    ui.weak(format!(
        "{} values, {} of them parameters, in {} modules",
        run.graph.nodes.len(),
        params.count(),
        run.graph.modules.len().saturating_sub(1),
    ));
    if let Some(difference) = &view.document.difference {
        comparison(ui, view, &difference.report, difference.by_key, actions);
    }
    published(ui, view, &run.graph.root, actions);
    let Some(snapshot) = &run.snapshot else {
        section(ui, "No run");
        ui.label("This file describes the model without results.");
        ends(ui, view, actions);
        return;
    };
    section(ui, "Requested results");
    list(ui, view, &snapshot.requested, actions);

    let failed: Vec<_> = with_outcome(run, &[Outcome::Failed, Outcome::MissingParam]);
    if !failed.is_empty() {
        section(ui, "Problems start here");
        list(ui, view, failed, actions);
        let blocked = snapshot.count(Outcome::Blocked);
        if blocked > 0 {
            ui.weak(format!("{blocked} more could not run because of these."));
        }
    }
    section(ui, "This run");
    for (outcome, text) in [
        (Outcome::Evaluated, "calculated"),
        (Outcome::Reused, "reused from an earlier run"),
        (Outcome::Skipped, "not needed"),
    ] {
        let count = snapshot.count(outcome);
        if count > 0 {
            ui.label(format!("{count} {text}"));
        }
    }
    ui.label(format!("Took {}", duration(snapshot.duration)));
    let unsaved = snapshot.records.values().filter(|record| {
        matches!(record.outcome, Outcome::Evaluated | Outcome::Reused)
            && record.value.is_none()
            && record.published.is_none()
    });
    let unsaved = unsaved.count();
    if unsaved > 0 {
        ui.add_space(4.0);
        ui.weak(format!(
            "{unsaved} calculated values were not saved. To see them here, retain them \
             and publish them or give their types a schema."
        ));
    }
}

/// Show graph endpoints independently of the model's publication list.
fn ends(ui: &mut Ui, view: &View, actions: &mut Vec<Action>) {
    let run = view.run;
    let last = run.graph.nodes.iter().filter(|(id, node)| {
        node.param.is_none() && !node.constant && run.consumers(id).is_empty()
    });
    section(ui, "Nodes without consumers");
    list(ui, view, last.map(|(id, _)| id), actions);
}

fn with_outcome<'a>(run: &'a Run, outcomes: &[Outcome]) -> Vec<&'a NodeId> {
    let records = run.snapshot.iter().flat_map(|snapshot| &snapshot.records);
    records
        .filter(|(_, record)| outcomes.contains(&record.outcome))
        .map(|(id, _)| id)
        .collect()
}

fn comparison(ui: &mut Ui, view: &View, report: &Report, by_key: bool, actions: &mut Vec<Action>) {
    let changes = view.document.difference.as_ref().map(|d| &d.changes);
    if changes.is_some_and(|changes| changes.is_empty()) {
        section(ui, "Nothing changed");
        ui.label("Every value that can be compared is the same in both runs.");
    }
    if !report.source_changes.is_empty() {
        section(ui, "Changed inputs");
        list(ui, view, &report.source_changes, actions);
    }
    let frontier: BTreeSet<_> = report
        .candidate_computed_frontier
        .union(&report.baseline_computed_frontier)
        .collect();
    if !frontier.is_empty() {
        section(ui, "First calculations to differ");
        list(ui, view, frontier, actions);
        ui.weak("The earliest differences found, which are not proof of the cause.");
    }
    let gaps = report
        .candidate_evidence_gaps
        .union(&report.baseline_evidence_gaps)
        .filter(|id| view.change(id) == Some(Change::Unknown))
        .count();
    if gaps > 0 {
        ui.weak(format!(
            "{gaps} values before these could not be compared, so a difference may start earlier."
        ));
    }
    let mut notes = Vec::new();
    if report.settings_changed {
        notes.push("The runs used different execution settings.");
    }
    if report.resource_context_changed {
        notes.push("The runs used different external resources.");
    }
    if report.implementation == graphwright::graph::BuildCompatibility::Changed {
        notes.push("The runs come from different builds of the model.");
    }
    if by_key {
        notes.push("The models were created separately, so values are matched by name.");
    }
    if !notes.is_empty() {
        section(ui, "About this comparison");
        for note in notes {
            ui.label(note);
        }
    }
}

fn breadcrumb<'a>(
    ui: &mut Ui,
    view: &View<'a>,
    mut parent: Option<&'a ModuleId>,
    actions: &mut Vec<Action>,
) {
    let mut trail = Vec::new();
    while let Some(id) = parent
        && trail.len() < 32
        && let Some(module) = view.run.graph.modules.get(id)
        && module.parent.is_some()
    {
        trail.push(id);
        parent = module.parent.as_ref();
    }
    if !trail.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for id in trail.into_iter().rev() {
                link(ui, view, &Item::Module(id.clone()), false, actions);
                ui.weak("/");
            }
        });
    }
}

fn node(ui: &mut Ui, view: &View, id: &NodeId, actions: &mut Vec<Action>) {
    let run = view.run;
    let Some(node) = run.node(id) else {
        return;
    };
    let record = run.record(id);
    breadcrumb(ui, view, Some(&node.module), actions);
    ui.heading(document::label(node));
    let text = canvas::description(node);
    if !text.is_empty() {
        ui.label(text);
    }
    value(ui, view, id, actions);
    why_changed(ui, view, id, actions);

    section(ui, "Where it comes from");
    ui.label(origin(node, record));
    if let Some(record) = record {
        problems(ui, view, id, record, actions);
    }
    if !node.arguments.is_empty() {
        inputs(ui, view, id, node, actions);
    }
    let consumers = run.consumers(id);
    section(ui, "Used by");
    if consumers.is_empty() {
        ui.weak("Nothing else in the model.");
    } else {
        list(ui, view, consumers, actions);
        let all = view.trace.downstream.len();
        if all > consumers.len() {
            ui.weak(format!("{all} values depend on it in total."));
        }
    }
    if let Some(record) = record
        && !record.diagnostics.is_empty()
    {
        section(ui, "Diagnostics");
        for diagnostic in &record.diagnostics {
            ui.label(format!("{}: {}", diagnostic.code, diagnostic.message));
            if let Some(details) = &diagnostic.details {
                ui.weak(document::brief(details));
            }
        }
    }
    ui.add_space(12.0);
    egui::CollapsingHeader::new("Technical details")
        .id_salt("technical")
        .show(ui, |ui| technical(ui, node, record));
}

fn value(ui: &mut Ui, view: &View, id: &NodeId, actions: &mut Vec<Action>) {
    let baseline = view.document.difference.as_ref().map(|d| &d.baseline);
    let mut runs = [view.run, &view.document.run].into_iter().chain(baseline);
    if runs.any(|run| matches!(run.value(id), Shown::Published(_))) {
        ui.add_space(8.0);
        results::inspect(ui, view, id, actions);
        saved(ui, view, id);
        return;
    }
    let show = |ui: &mut Ui, shown: Shown, color: Color32| match shown {
        Shown::Value(value) => {
            ui.label(
                RichText::new(document::brief(value))
                    .size(20.0)
                    .color(color),
            )
            .on_hover_text(clipped(value.to_string(), 600));
        }
        Shown::Published(value) => {
            ui.label(document::published_text(value));
        }
        Shown::Default(value) => {
            ui.label(
                RichText::new(document::brief(value))
                    .size(20.0)
                    .color(color),
            );
            ui.weak("The model's default.");
        }
        Shown::Missing(reason) => {
            ui.label(RichText::new(reason).size(16.0).color(theme::MUTED));
        }
    };
    ui.add_space(8.0);
    let changed = view
        .document
        .difference
        .as_ref()
        .and_then(|difference| Some((difference, *difference.changes.get(id)?)));
    let Some((difference, change)) = changed else {
        let current = view.run.value(id);
        show(ui, current, theme::TEXT);
        if let Shown::Value(value) = current {
            raw(ui, "Full value", value);
        }
        return;
    };
    let (before, after) = (difference.baseline.value(id), view.document.run.value(id));
    egui::Grid::new("before_after")
        .num_columns(2)
        .spacing([14.0, 6.0])
        .show(ui, |ui| {
            ui.weak("Baseline");
            ui.vertical(|ui| show(ui, before, theme::TEXT));
            ui.end_row();
            ui.weak("Candidate");
            ui.vertical(|ui| show(ui, after, theme::change(change)));
            ui.end_row();
        });
    if let (Shown::Value(before), Shown::Value(after)) = (before, after) {
        if let Some(delta) = document::delta(before, after) {
            ui.colored_label(theme::CHANGED, delta);
        } else if before.is_array() || before.is_object() {
            parts(ui, before, after, true);
        }
        raw(ui, "Full baseline value", before);
        raw(ui, "Full candidate value", after);
    } else {
        ui.weak(match change {
            Change::Unknown => "It was recalculated, but its value is not saved in both runs.",
            Change::OneSided | Change::Blocked | Change::NotSet => {
                "Only one of the runs has this value."
            }
            Change::Added => "Added in the candidate.",
            Change::Removed => "Removed in the candidate.",
            _ => "The values cannot be compared.",
        });
    }
}

fn parts(ui: &mut Ui, before: &Json, after: &Json, open: bool) {
    let (parts, total) = document::differences(before, after);
    egui::CollapsingHeader::new(format!("{total} parts differ"))
        .id_salt("parts")
        .default_open(open)
        .show(ui, |ui| {
            for (path, before, after) in &parts {
                ui.label(format!("{path}: {before} ➡ {after}"));
            }
            if total > parts.len() {
                ui.weak(format!("and {} more", total - parts.len()));
            }
        });
}

/// The complete encoded value behind a published one, if it was saved.
fn saved(ui: &mut Ui, view: &View, id: &NodeId) {
    let value = |run: &'_ Run| run.record(id).and_then(|record| record.value.clone());
    let Some(difference) = &view.document.difference else {
        if let Some(value) = value(view.run) {
            raw(ui, "Full value", &value);
        }
        return;
    };
    let (before, after) = (value(&difference.baseline), value(&view.document.run));
    if let (Some(before), Some(after)) = (&before, &after)
        && before != after
    {
        parts(ui, before, after, false);
    }
    if let Some(value) = before {
        raw(ui, "Full baseline value", &value);
    }
    if let Some(value) = after {
        raw(ui, "Full candidate value", &value);
    }
}

fn raw(ui: &mut Ui, title: &str, value: &Json) {
    if value.is_array() || value.is_object() {
        egui::CollapsingHeader::new(title)
            .id_salt(title)
            .show(ui, |ui| {
                let text = serde_json::to_string_pretty(value).unwrap_or_default();
                ui.monospace(clipped(text, RAW_LIMIT));
            });
    }
}

fn clipped(mut text: String, limit: usize) -> String {
    if let Some((end, _)) = text.char_indices().nth(limit) {
        text.truncate(end);
        text.push('…');
    }
    text
}

fn why_changed(ui: &mut Ui, view: &View, id: &NodeId, actions: &mut Vec<Action>) {
    if view.change(id).is_none() {
        return;
    }
    let reasons = view.document.reasons(id);
    let direct: BTreeSet<_> = view
        .run
        .dependencies(id)
        .iter()
        .filter(|id| view.change(id).is_some())
        .collect();
    let sources = view.document.sources(id);
    if reasons.is_empty() && direct.is_empty() && sources.is_empty() {
        return;
    }
    section(ui, "What changed before it");
    for reason in reasons {
        ui.label(reason);
    }
    if !direct.is_empty() {
        ui.label("Direct inputs that differ:");
        list(ui, view, direct.iter().copied(), actions);
    }
    let further: Vec<_> = sources.iter().filter(|id| !direct.contains(id)).collect();
    if !further.is_empty() {
        ui.label("Model inputs that differ further back:");
        list(ui, view, further, actions);
    }
}

fn origin(node: &NodeDescription, record: Option<&NodeRecord>) -> String {
    if node.param.is_some() {
        return "A parameter, set by whoever runs the model.".into();
    }
    if node.constant {
        return "A constant fixed when the model was built.".into();
    }
    let by = match &node.callable {
        Some(callable) => format!(" by {}", short(callable)),
        None if node.conditional => " by choosing between its inputs".into(),
        None => String::new(),
    };
    let Some(record) = record else {
        return format!("Calculated{by}.");
    };
    match record.outcome {
        Outcome::Evaluated if record.unchanged_from.is_some() => {
            format!("Calculated in this run{by}. The result equals an earlier one.")
        }
        Outcome::Evaluated => {
            format!(
                "Calculated in this run{by}, in {}.",
                duration(record.duration)
            )
        }
        Outcome::Reused => {
            let source = record.provenance.as_ref().map(|origin| {
                let id = origin.execution.to_string();
                format!(" {}", &id[..8])
            });
            format!(
                "Calculated{by} in an earlier run{} and reused, because nothing it reads changed.",
                source.unwrap_or_default()
            )
        }
        Outcome::Failed => format!("Calculated{by}, which failed."),
        Outcome::Blocked => format!("Calculated{by}, but an input was not available."),
        Outcome::Skipped => format!("Calculated{by}, but nothing requested needed it."),
        Outcome::Param | Outcome::Constant | Outcome::MissingParam => format!("Calculated{by}."),
    }
}

/// The last segment of a Rust path.
fn short(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

fn problems(ui: &mut Ui, view: &View, id: &NodeId, record: &NodeRecord, actions: &mut Vec<Action>) {
    if let Some(error) = &record.error {
        ui.colored_label(theme::FAILED, error);
        for source in &record.error_sources {
            ui.weak(format!("Caused by: {source}"));
        }
    }
    if let Some(error) = &record.publication_error {
        ui.colored_label(theme::FAILED, format!("It could not be published. {error}"));
    }
    let Some(snapshot) = view.run.snapshot.as_ref() else {
        return;
    };
    if record.blocked_by.is_empty() {
        return;
    }
    let paths = snapshot.blocked_paths(id).unwrap_or_default();
    for root in &record.blocked_by {
        ui.add_space(4.0);
        ui.colored_label(theme::FAILED, "Blocked by");
        let direct = [id.clone(), root.clone()];
        let path = paths.get(root).map_or(&direct[..], Vec::as_slice);
        ui.horizontal_wrapped(|ui| {
            for (index, step) in path.iter().skip(1).enumerate() {
                if index > 0 {
                    ui.weak("⬅");
                }
                link(ui, view, &Item::Node(step.clone()), true, actions);
            }
        });
    }
}

fn inputs(
    ui: &mut Ui,
    view: &View,
    id: &NodeId,
    node: &NodeDescription,
    actions: &mut Vec<Action>,
) {
    section(ui, "Inputs");
    let mut left = LISTED;
    for argument in &node.arguments {
        let members: Vec<&NodeId> = match argument {
            Argument::Scalar(id) => vec![id],
            Argument::Ordered(members) | Argument::Keyed(members) => {
                members.iter().map(|(_, id)| id).collect()
            }
        };
        if !matches!(argument, Argument::Scalar(_)) {
            ui.weak(format!("A collection of {}", members.len()));
        }
        for &input in members.iter().take(left) {
            ui.horizontal_wrapped(|ui| {
                link(ui, view, &Item::Node(input.clone()), true, actions);
                let color = view.change(input).map_or(theme::MUTED, theme::change);
                ui.colored_label(color, canvas::value_line(view, input));
                if view.run.used(input, id) == Some(false) {
                    ui.weak("(not read in this run)");
                }
            });
        }
        if members.len() > left {
            ui.weak(format!("and {} more", members.len() - left));
        }
        left = left.saturating_sub(members.len());
    }
    let all = view.trace.upstream.len();
    if all > node.dependencies.len() {
        ui.weak(format!("{all} values feed it in total."));
    }
}

fn technical(ui: &mut Ui, node: &NodeDescription, record: Option<&NodeRecord>) {
    let mut rows = vec![
        ("Path", node.path.clone()),
        ("Rust type", node.rust_type.clone()),
        ("Schema", node.schema.clone().unwrap_or("none".into())),
    ];
    if let Some(callable) = &node.callable {
        rows.push(("Function", callable.clone()));
    }
    if let Some(record) = record {
        rows.push(("Outcome", format!("{:?}", record.outcome)));
        if let Some(origin) = &record.provenance {
            rows.push(("Produced by run", origin.execution.to_string()));
            rows.push(("Value version", origin.value_revision.to_string()));
        }
        if let Some(error) = &record.encoding_error {
            rows.push(("Not saved because", error.clone()));
        }
    }
    for (name, text) in rows {
        ui.weak(name);
        ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
    }
}

fn module(ui: &mut Ui, view: &View, id: &ModuleId, actions: &mut Vec<Action>) {
    let Some(module) = view.run.graph.modules.get(id) else {
        return;
    };
    breadcrumb(ui, view, module.parent.as_ref(), actions);
    ui.heading(navigator::name(view, &Item::Module(id.clone()), false));
    if !module.description.is_empty() {
        ui.label(&module.description);
    }
    published(ui, view, id, actions);
    let inside = &view.trace.selected;
    let changed: Vec<_> = inside
        .iter()
        .filter(|id| view.change(id).is_some())
        .collect();
    let members = module.members.as_ref().map_or(String::new(), |members| {
        format!("A collection of {}. ", members.len())
    });
    ui.weak(format!("{members}{} values.", inside.len()));
    let open = view.expanded.contains(id);
    if ui
        .button(if open { "Close on map" } else { "Open on map" })
        .clicked()
    {
        actions.push(Action::Toggle(id.clone()));
    }

    let takes: BTreeSet<_> = inside
        .iter()
        .flat_map(|id| view.run.dependencies(id))
        .filter(|id| !inside.contains(*id))
        .collect();
    let gives: BTreeSet<_> = inside
        .iter()
        .filter(|id| view.run.consumers(id).iter().any(|id| !inside.contains(id)))
        .collect();
    let goes_to: BTreeSet<_> = gives
        .iter()
        .flat_map(|id| view.run.consumers(id))
        .filter(|id| !inside.contains(*id))
        .collect();
    for (title, ids, none) in [
        ("Takes in", takes, "Nothing from other modules."),
        ("Gives out", gives, "Nothing outside reads its values."),
        ("Read by", goes_to, ""),
    ] {
        if !ids.is_empty() {
            section(ui, title);
            list(ui, view, ids, actions);
        } else if !none.is_empty() {
            section(ui, title);
            ui.weak(none);
        }
    }
    if !changed.is_empty() {
        section(ui, "Changed inside");
        list(ui, view, changed, actions);
    }
}

fn duration(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds >= 1.0 {
        format!("{seconds:.2} s")
    } else if seconds >= 1e-3 {
        format!("{:.1} ms", seconds * 1e3)
    } else {
        format!("{:.0} µs", seconds * 1e6)
    }
}
