use super::*;
use crate::binding::Draft;
use session::Status;
use session::core::{Engine, ExecutionContext, GraphBuilder, ModuleId, Param, graph::NodeOptions};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);
const TEST_FILES: host::FileActions<TestModel> = host::FileActions {
    new: None,
    open: None,
};

type Reply = Sender<std::result::Result<Vec<String>, &'static str>>;
struct Reader(Sender<Reply>);

struct TestModel {
    budget: Param<u32>,
    input: Param<u32>,
    selected: Param<String>,
    optional: Param<Option<String>>,
    mode: Param<Mode>,
    parent: Param<u32>,
    choices: Node<Vec<String>>,
    count: Node<usize>,
    groups: Vec<(ModuleId, Param<u32>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
enum Mode {
    #[serde(rename = "draft")]
    Draft,
    #[serde(rename = "approved")]
    Approved,
}

impl Value for Mode {}

impl std::fmt::Display for Mode {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Draft => "Draft",
            Self::Approved => "Approved",
        })
    }
}

impl ModelDefinition for TestModel {
    type Config = Vec<String>;

    fn build(builder: &mut GraphBuilder, config: Self::Config) -> Result<Self> {
        let root = builder.root("sample", "sample", "egui-layout-test")?;
        builder.register::<Mode>("test-mode@1")?;
        builder.register::<Option<String>>("test-choice@1")?;
        let budget = builder.param(&root, "budget", "budget", Some(1200), Default::default())?;
        let input = builder.param(&root, "input", "input", Some(3), Default::default())?;
        let selected = builder.param(
            &root,
            "selected",
            "selected",
            Some("operations".into()),
            Default::default(),
        )?;
        let choices =
            builder.reserve(&root, "choices", "choices", NodeOptions::new("choices@1"))?;
        let parent = builder.param(&root, "parent", "parent", Some(1_u32), Default::default())?;
        let optional = builder.param(
            &root,
            "optional",
            "optional",
            Some(None),
            Default::default(),
        )?;
        let mode = builder.param(&root, "mode", "mode", Some(Mode::Draft), Default::default())?;
        let count = builder.reserve(&root, "count", "count", NodeOptions::new("count@1"))?;
        let reader = builder.context().resource::<Reader>()?;
        builder.try_define(choices, (parent,), move |_: &u32| {
            let (send, receive) = mpsc::channel();
            reader.0.send(send).map_err(|_| "reader disconnected")?;
            receive
                .recv_timeout(TIMEOUT)
                .map_err(|_| "reader timed out")?
        })?;
        builder.define(count, (choices,), Vec::len)?;
        let groups = config
            .into_iter()
            .map(|key| {
                let group = builder.module(&root, &key, &key, "group@1")?;
                let input = builder.param(&group, "size", "size", Some(3), Default::default())?;
                Ok((group.module_id().clone(), input))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            budget,
            input,
            selected,
            optional,
            mode,
            parent,
            choices,
            count,
            groups,
        })
    }
}

#[test]
fn choices_and_static_enum_restore_through_one_transaction_and_reject_stale_results() -> Result<()>
{
    let (reads_tx, reads) = mpsc::channel();
    let (updates_tx, updates) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(Vec::new())?;
    let session = Session::new(engine, initial, move || {
        let _ = updates_tx.send(());
    })?;
    let ctx = egui::Context::default();
    let mut bindings = Bindings::default();
    let mut time = 0.0;
    let mut render = || {
        let view = session.view();
        let model = view.model();
        let mut enabled = false;
        time += 0.1;
        let output = ctx.run_ui(input(650.0, time, vec![]), |ui| {
            let mut frame = bindings.frame(&view);
            let mut gw = ModelUi::new(ui, &mut frame, None, &TEST_FILES);
            let id = |row: &String| row.split_once('|').unwrap().0.to_owned();
            let label = |row: &String| row.split_once('|').unwrap().1.to_owned();
            gw.param_editor(model.mode)
                .select(&[Mode::Draft, Mode::Approved]);
            for placement in [0, 1] {
                enabled = gw
                    .param_editor(model.optional)
                    .placement(placement)
                    .select_optional_from(model.choices, id, label)
                    .unwrap()
                    .enabled();
            }
            gw.show_result(model.count);
            frame.finish(&session).unwrap();
        });
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(text) = &shape.shape {
                    Some(text.galley.text().to_owned())
                } else {
                    None
                }
            })
            .collect();
        (enabled, labels)
    };
    assert!(!render().0);
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Ok(vec!["operations|Operations".into()]))
        .unwrap();
    let ready = until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    assert!(render().1.contains(&"Select an option".into()));

    let mut commands = ready.commands();
    let model = ready.model();
    commands.set(
        model.mode,
        ready.scenario().param_version(model.mode)?,
        Mode::Approved,
    );
    commands.check(|tx| {
        tx.get(tx.model().optional)?
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| Error::State("approval needs a selection".into()))
    });
    assert!(session.commit(commands).is_err());
    assert_eq!(session.view().token(), ready.token());

    let mut commands = ready.commands();
    commands.set(
        model.mode,
        ready.scenario().param_version(model.mode)?,
        Mode::Approved,
    );
    commands.set(
        model.optional,
        ready.scenario().param_version(model.optional)?,
        Some("operations".into()),
    );
    commands.check(|tx| {
        assert!(matches!(tx.get(tx.model().mode)?, Mode::Approved));
        assert_eq!(tx.get(tx.model().optional)?.as_deref(), Some("operations"));
        Ok(())
    });
    let temp = std::env::temp_dir().join(format!(
        "graphwright-choices-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let file = Scratch(temp);
    commands.save(&file.0);
    session.commit(commands)?.file.unwrap()?;
    let (_, labels) = render();
    assert!(labels.contains(&"Approved".to_owned()));
    assert_eq!(
        labels.iter().filter(|label| *label == "Operations").count(),
        2
    );
    assert!(std::fs::read_to_string(&file.0)?.contains(r#""value": "approved""#));

    let active = session.view();
    session.edit(active.token(), |tx| tx.set(tx.model().parent, 2))?;
    assert!(!render().0);
    let obsolete = reads.recv_timeout(TIMEOUT).unwrap();
    let active = session.view();
    session.edit(active.token(), |tx| {
        tx.set(tx.model().parent, 3)?;
        tx.set(tx.model().optional, None)?;
        tx.set(tx.model().mode, Mode::Draft)
    })?;
    assert!(
        session
            .view()
            .get(session.view().model().optional)?
            .is_none()
    );
    session.open(session.view().token(), &file.0)?;
    let restored = session.view();
    assert_eq!(restored.get(restored.model().parent)?, &1);
    assert_eq!(
        restored.get(restored.model().optional)?.as_deref(),
        Some("operations")
    );
    let (_, labels) = render();
    assert!(labels.contains(&"Approved".to_owned()));
    assert_eq!(
        labels.iter().filter(|label| *label == "operations").count(),
        2
    );
    let restored_read = reads.recv_timeout(TIMEOUT).unwrap();
    obsolete
        .send(Ok(vec!["operations|Obsolete".into()]))
        .unwrap();
    restored_read.send(Ok(vec!["other|Other".into()])).unwrap();
    let current = until(
        &session,
        &updates,
        |status| matches!(status, Status::Ready(rows) if rows.as_slice() == ["other|Other"]),
    );
    let (enabled, labels) = render();
    assert!(enabled);
    assert_eq!(
        labels
            .iter()
            .filter(|label| *label == "Selection unavailable")
            .count(),
        2
    );
    assert_eq!(
        current.get(current.model().optional)?.as_deref(),
        Some("operations")
    );
    assert!(!labels.contains(&"Obsolete".into()));
    loop {
        let view = session.view();
        if view.result(view.model().count)?.current() == Some(&1) {
            break;
        }
        updates.recv_timeout(TIMEOUT).unwrap();
    }
    assert!(render().1.contains(&"1".into()));

    session.edit(session.view().token(), |tx| {
        tx.invalidate(tx.model().choices)
    })?;
    assert!(!render().0);
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Ok(vec![
            "other|Other".into(),
            "operations|Operations renamed".into(),
        ]))
        .unwrap();
    until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    let (enabled, labels) = render();
    assert!(enabled);
    assert_eq!(
        labels
            .iter()
            .filter(|label| *label == "Operations renamed")
            .count(),
        2
    );

    for (rows, expected) in [
        (vec![], "No choices available"),
        (
            vec![
                "operations|Operations".into(),
                "operations|Duplicate".into(),
            ],
            "Duplicate choice IDs",
        ),
    ] {
        session.edit(session.view().token(), |tx| {
            tx.invalidate(tx.model().choices)
        })?;
        assert!(!render().0);
        reads.recv_timeout(TIMEOUT).unwrap().send(Ok(rows)).unwrap();
        until(&session, &updates, |status| {
            matches!(status, Status::Ready(_))
        });
        let (enabled, labels) = render();
        assert!(!enabled);
        assert!(labels.contains(&expected.to_owned()));
    }
    session.edit(session.view().token(), |tx| {
        tx.invalidate(tx.model().choices)
    })?;
    assert!(!render().0);
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Err("offline"))
        .unwrap();
    let failed = until(&session, &updates, |status| {
        matches!(status, Status::Failed { .. })
    });
    let (enabled, labels) = render();
    assert!(!enabled);
    assert!(labels.iter().any(|label| label.contains("offline")));
    assert_eq!(
        failed.get(failed.model().optional)?.as_deref(),
        Some("operations")
    );
    assert_eq!(failed.token().generation, restored.token().generation);
    assert!(matches!(reads.try_recv(), Err(mpsc::TryRecvError::Empty)));
    Ok(())
}

#[test]
fn department_choices_stay_ready_through_budget_and_headcount_edits() -> Result<()> {
    let (reads_tx, reads) = mpsc::channel();
    let (updates_tx, updates) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(Vec::new())?;
    let session = Session::new(engine, initial, move || {
        let _ = updates_tx.send(());
    })?;
    submit(&session, &session.view())?;
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Ok(vec!["operations".into()]))
        .unwrap();
    until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });

    for (budget, headcount) in [(1400, 7), (1600, 9), (1300, 8)] {
        for (param, value) in [
            (session.view().model().budget, budget),
            (session.view().model().input, headcount),
        ] {
            let before = session.view();
            session.edit(before.token(), |tx| tx.set(param, value))?;
            let after = session.view();
            let observed = after.result(after.model().choices)?;
            assert!(
                matches!(observed.status, Status::Ready(choices) if choices == &["operations"]),
                "selector choices changed availability immediately after an unrelated edit: {observed:?}"
            );
            submit(&session, &after)?;
        }
    }
    assert!(matches!(reads.try_recv(), Err(mpsc::TryRecvError::Empty)));
    Ok(())
}

/// Record the cursor position after each binding. This is where egui will
/// place the next control on screen.
fn layout(ctx: &egui::Context, bindings: &mut Bindings, view: &View<TestModel>) -> [egui::Pos2; 4] {
    let model = view.model();
    let mut positions = [egui::Pos2::ZERO; 4];
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(540.0, 400.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run_ui(input, |ui| {
        let mut frame = bindings.frame(view);
        frame.text_at(ui, "main", "Headcount", model.input);
        positions[0] = ui.cursor().min;
        ui.scope(|ui| {
            ui.set_width(254.0);
            frame.text_at(ui, "sidebar", "Headcount", model.input);
            positions[1] = ui.cursor().min;
        });
        ModelUi::new(ui, &mut frame, None, &TEST_FILES)
            .param_editor(model.selected)
            .placement("department")
            .label("Department")
            .select_from(model.choices, Clone::clone, ToString::to_string);
        positions[2] = ui.cursor().min;
        frame.value_at(ui, (), "Group allocation", model.count, ToString::to_string);
        positions[3] = ui.cursor().min;
    });
    positions
}

fn until(
    session: &Session<TestModel>,
    updates: &Receiver<()>,
    condition: impl Fn(&Status<'_, Vec<String>>) -> bool,
) -> std::sync::Arc<View<TestModel>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let view = session.view();
        if condition(&view.result(view.model().choices).unwrap().status) {
            return view;
        }
        updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
}

fn submit(session: &Session<TestModel>, view: &View<TestModel>) -> Result<()> {
    let mut demand = view.demand();
    demand.request(view.model().choices)?;
    demand.request(view.model().count)?;
    session.submit(demand)
}

#[test]
fn drafts_and_computation_states_keep_following_controls_in_place() -> Result<()> {
    let (reads_tx, reads) = mpsc::channel();
    let (updates_tx, updates) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(Vec::new())?;
    let session = Session::new(engine, initial, move || {
        let _ = updates_tx.send(());
    })?;
    let ctx = egui::Context::default();
    let mut bindings = Bindings::default();
    let view = session.view();
    let before = layout(&ctx, &mut bindings, &view);
    submit(&session, &view)?;
    let first = reads.recv_timeout(TIMEOUT).unwrap();
    let running = until(&session, &updates, |status| {
        matches!(status, Status::Waiting | Status::Running)
    });
    assert_eq!(layout(&ctx, &mut bindings, &running), before);

    first.send(Ok(vec!["finance".into()])).unwrap();
    let ready = until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    assert_eq!(layout(&ctx, &mut bindings, &ready), before);
    if std::env::var_os("GRAPHWRIGHT_MEASURE_LAYOUT").is_some() {
        let mut frames = [Duration::ZERO; 128];
        for elapsed in &mut frames {
            let start = Instant::now();
            std::hint::black_box(layout(&ctx, &mut bindings, &ready));
            *elapsed = start.elapsed();
        }
        frames.sort_unstable();
        println!(
            "128 settled egui frames, p50 {:.1} µs, p95 {:.1} µs, cursor positions {before:?}",
            frames[64].as_secs_f64() * 1e6,
            frames[121].as_secs_f64() * 1e6
        );
    }

    let input = ready.scenario().graph().node_id(ready.model().input)?;
    for control in bindings
        .controls
        .values_mut()
        .filter(|control| &control.node == input)
    {
        control.draft = Some(Draft {
            value: Box::new("invalid".to_owned()),
            base: ready.scenario().param_version(ready.model().input)?,
        });
        control.error =
            Some("The input must be a positive number with no fractional component.".into());
    }
    assert_eq!(layout(&ctx, &mut bindings, &ready), before);

    session.edit(ready.token(), |tx| tx.invalidate(ready.model().choices))?;
    let refreshing = session.view();
    assert!(refreshing.result(ready.model().choices)?.outdated.is_some());
    assert_eq!(layout(&ctx, &mut bindings, &refreshing), before);
    submit(&session, &refreshing)?;
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Err("directory unavailable"))
        .unwrap();
    let failed = until(&session, &updates, |status| {
        matches!(status, Status::Failed { .. })
    });
    assert_eq!(layout(&ctx, &mut bindings, &failed), before);
    assert_eq!(failed.get(failed.model().selected)?, "operations");
    Ok(())
}

fn input(width: f32, time: f64, events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 420.0),
        )),
        time: Some(time),
        events,
        ..Default::default()
    }
}

fn pointer(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn nested_layouts_capture_edits_and_demand_across_passes() -> Result<()> {
    let (reads_tx, reads) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(vec!["first".into()])?;
    let ctx = egui::Context::default();
    let host = Host::new(&ctx, engine, initial)?;
    let calls = Arc::new(AtomicUsize::new(0));
    let start = host.session().view();
    let button = std::cell::Cell::new(egui::Pos2::ZERO);
    let mut renders = 0;
    let mut render = |ui: &mut Ui| {
        renders += 1;
        host.show(ui, |gw| {
            let captured = gw.view();
            let frame = std::ptr::from_ref(&*gw.frame);
            assert_eq!(captured.token(), start.token());
            gw.panel(egui::Panel::left("test sidebar"), |gw| {
                gw.ui.label("Sidebar");
            });
            gw.central_panel(egui::CentralPanel::default(), |gw| {
                gw.scroll_area(egui::ScrollArea::vertical(), |gw| {
                    gw.frame(egui::Frame::NONE, |gw| {
                        gw.vertical(|gw| {
                            let row = gw.horizontal_wrapped(|gw| {
                                assert!(std::ptr::eq(gw.view(), captured));
                                assert!(std::ptr::eq(&*gw.frame, frame));
                                let model = gw.model();
                                let response = gw.ui.button("Apply and add group");
                                if response.clicked() {
                                    assert!(gw.frame.demand.is_empty());
                                    gw.show_result(model.count);
                                    assert!(!gw.frame.demand.is_empty());
                                    gw.param_editor(model.budget).edit(|_, editor| {
                                        editor.set_draft(1450_u32);
                                        editor.stage_write(1450);
                                    });
                                    let calls = calls.clone();
                                    gw.edit_config(move |groups| {
                                        calls.fetch_add(1, Ordering::SeqCst);
                                        groups.push("second".into());
                                        Ok(())
                                    });
                                    gw.ui.ctx().request_discard("discard the input pass");
                                    assert_eq!(host.session().view().token(), start.token());
                                }
                                response
                            });
                            assert!(row.response.rect.contains(row.inner.rect.center()));
                            button.set(row.inner.rect.center());
                        });
                    });
                });
            });
        });
    };
    let _ = ctx.run_ui(input(500.0, 0.0, vec![]), &mut render);
    let _ = ctx.run_ui(
        input(
            500.0,
            0.01,
            vec![
                egui::Event::PointerMoved(button.get()),
                pointer(button.get(), true),
            ],
        ),
        &mut render,
    );
    let output = ctx.run_ui(
        input(500.0, 0.02, vec![pointer(button.get(), false)]),
        &mut render,
    );
    assert_eq!(output.platform_output.num_completed_passes, 2);
    assert_eq!(renders, 4);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let committed = host.session().view();
    assert_eq!(committed.get(committed.model().budget)?, &1450);
    assert_eq!(committed.model().groups.len(), 2);
    assert!(reads.try_recv().is_err());

    let _ = ctx.run_ui(input(500.0, 0.03, vec![]), |ui| {
        host.show(ui, |gw| {
            let captured = gw.view();
            let result = gw.with_ui(
                |ui, render| ui.group(|ui| (render(ui), render(ui))),
                |gw| {
                    assert!(std::ptr::eq(gw.view(), captured));
                    assert_eq!(captured.token(), committed.token());
                    gw.show_result(captured.model().count);
                    1450
                },
            );
            assert_eq!(result.inner, (Some(1450), None));
        });
    });
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Ok(vec!["finance".into()]))
        .unwrap();
    assert!(reads.try_recv().is_err());
    Ok(())
}

#[test]
fn conflicting_native_drafts_survive_and_rejected_frame_still_requests_results() -> Result<()> {
    let (reads_tx, reads) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(Vec::new())?;
    let ctx = egui::Context::default();
    let host = Host::new(&ctx, engine, initial)?;
    let start = host.session().view();
    let _ = ctx.run_ui(input(500.0, 0.0, vec![]), |ui| {
        host.render(ui, |ui, view, pass, _| {
            for (placement, edited) in [("left", 1400_u32), ("right", 1800_u32)] {
                let mut editor = pass.bind_at(ui, placement, view.model().budget).unwrap();
                assert_eq!(editor.committed(), &1200);
                editor.set_draft(edited);
                editor.stage_write(edited);
            }
            pass.request_result(view.model().choices).unwrap();
        });
    });
    let read = reads.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(host.session().view().token(), start.token());
    read.send(Ok(vec!["operations".into()])).unwrap();
    let _ = ctx.run_ui(input(500.0, 0.01, vec![]), |ui| {
        host.render(ui, |ui, view, pass, notice| {
            assert!(notice.is_some_and(|notice| notice.error));
            let mut first = pass.bind_at(ui, "left", view.model().budget).unwrap();
            assert_eq!(first.draft::<u32>(), Some(&1400));
            assert!(
                first
                    .error()
                    .is_some_and(|error| error.contains("Multiple editors"))
            );
            first.stage_write(1400);
        });
    });
    let _ = ctx.run_ui(input(500.0, 0.02, vec![]), |ui| {
        host.render(ui, |ui, view, pass, _| {
            let mut second = pass.bind_at(ui, "right", view.model().budget).unwrap();
            assert_eq!(second.committed(), &1400);
            assert_eq!(second.draft::<u32>(), Some(&1800));
            assert!(second.conflicted());
            second.stage_overwrite(1800);
        });
    });
    let saved = host.session().view();
    assert_eq!(saved.get(saved.model().budget)?, &1800);
    Ok(())
}

#[test]
fn native_text_focus_follows_the_group_and_reopen_starts_new_drafts() -> Result<()> {
    let (reads_tx, _reads) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(vec!["first".into(), "second".into()])?;
    let ctx = egui::Context::default();
    let host = Host::new(&ctx, engine, initial)?;
    let first = host.session().view().model().groups[0].0.clone();
    let path = std::env::temp_dir().join(format!("graphwright-egui-{}.json", std::process::id()));
    host.session().save(&host.session().view(), &path)?;
    let original_editor = std::cell::Cell::new(None);
    let draw = |ui: &mut Ui, check_order: Option<usize>, expect_draft: bool| {
        host.render(ui, |ui, view, pass, _| {
            for (position, (module, param)) in view.model().groups.iter().enumerate() {
                pass.scope(ui, module, |ui, pass| {
                    let mut binding = pass.bind(ui, *param).unwrap();
                    let mut text = binding
                        .draft::<String>()
                        .cloned()
                        .unwrap_or_else(|| binding.committed().to_string());
                    let id = binding.id().with("text");
                    if module == &first {
                        if let Some(order) = check_order {
                            assert_eq!(position, order);
                            assert_eq!(id == original_editor.get().unwrap(), expect_draft);
                            assert_eq!(binding.draft::<String>().is_some(), expect_draft);
                        } else {
                            original_editor.set(Some(id));
                        }
                    }
                    let response = ui.add(egui::TextEdit::singleline(&mut text).id(id));
                    if response.changed() {
                        binding.set_draft(text);
                    }
                    if module == &first && expect_draft {
                        assert!(response.has_focus());
                    }
                });
            }
        });
    };
    let _ = ctx.run_ui(input(500.0, 0.0, vec![]), |ui| draw(ui, None, false));
    ctx.memory_mut(|memory| memory.request_focus(original_editor.get().unwrap()));
    let _ = ctx.run_ui(
        input(500.0, 0.01, vec![egui::Event::Text("9".into())]),
        |ui| draw(ui, None, false),
    );
    let mut commands = host.session().view().commands();
    commands.configure(
        |groups| {
            groups.reverse();
            Ok(())
        },
        |_| Ok(()),
    );
    host.session().commit(commands)?;
    let _ = ctx.run_ui(input(500.0, 0.02, vec![]), |ui| draw(ui, Some(1), true));

    let mut delete = host.session().view().commands();
    delete.configure(
        |groups| {
            groups.retain(|group| group != "first");
            Ok(())
        },
        |_| Ok(()),
    );
    host.session().commit(delete)?;
    let _ = ctx.run_ui(input(500.0, 0.03, vec![]), |ui| draw(ui, None, false));
    host.session().open(host.session().view().token(), &path)?;
    std::fs::remove_file(path)?;
    let _ = ctx.run_ui(input(500.0, 0.04, vec![]), |ui| draw(ui, Some(0), false));
    Ok(())
}

#[test]
fn cosmetic_spinner_waits_for_the_clock_and_settled_demand_is_quiet() -> Result<()> {
    let (reads_tx, reads) = mpsc::channel();
    let (updates_tx, updates) = mpsc::channel();
    let wakes = Arc::new(AtomicUsize::new(0));
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(Vec::new())?;
    let session = Session::new(engine, initial, {
        let wakes = wakes.clone();
        move || {
            wakes.fetch_add(1, Ordering::SeqCst);
            let _ = updates_tx.send(());
        }
    })?;
    let mut bindings = Bindings::default();
    bindings.set_spinner_delay(Duration::from_millis(180));
    let ctx = egui::Context::default();
    let mut spinner_frame = |time| {
        let view = session.view();
        let output = ctx.run_ui(input(500.0, time, vec![]), |ui| {
            let mut frame = bindings.frame(&view);
            frame.value_at(ui, (), "Choices", view.model().choices, |items| {
                items.join(", ")
            });
            frame.finish(&session).unwrap();
        });
        output
            .shapes
            .iter()
            .any(|shape| matches!(shape.shape, egui::Shape::Path(_)))
    };
    assert!(!spinner_frame(0.0));
    reads
        .recv_timeout(TIMEOUT)
        .unwrap()
        .send(Ok(vec!["operations".into()]))
        .unwrap();
    let ready = until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    assert!(!spinner_frame(0.10));
    assert!(!spinner_frame(0.25));
    session.edit(ready.token(), |tx| tx.invalidate(ready.model().choices))?;
    assert!(!spinner_frame(0.30));
    let held = reads.recv_timeout(TIMEOUT).unwrap();
    assert!(!spinner_frame(0.47));
    assert!(spinner_frame(0.50));
    held.send(Err("offline")).unwrap();
    until(&session, &updates, |status| {
        matches!(status, Status::Failed { .. })
    });
    assert!(!spinner_frame(0.52));
    let settled_wakes = wakes.load(Ordering::SeqCst);
    for time in [0.55, 0.60, 0.65, 0.70] {
        assert!(!spinner_frame(time));
    }
    assert_eq!(wakes.load(Ordering::SeqCst), settled_wakes);
    Ok(())
}

#[test]
fn selector_slider_and_coherent_section_keep_geometry_across_layouts() -> Result<()> {
    let (reads_tx, reads) = mpsc::channel();
    let (updates_tx, updates) = mpsc::channel();
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(reads_tx), "layout-reader@1")?,
    );
    let initial = engine.create::<TestModel>(Vec::new())?;
    let session = Session::new(engine, initial, move || {
        let _ = updates_tx.send(());
    })?;
    let missing = session.view();
    submit(&session, &missing)?;
    let pending_read = reads.recv_timeout(TIMEOUT).unwrap();
    let pending = session.view();
    pending_read.send(Ok(vec!["operations".into()])).unwrap();
    let ready = loop {
        let view = until(&session, &updates, |status| {
            matches!(status, Status::Ready(_))
        });
        if view.result(view.model().count)?.current() == Some(&1) {
            break view;
        }
        updates.recv_timeout(TIMEOUT).unwrap();
    };
    session.edit(ready.token(), |tx| tx.invalidate(ready.model().choices))?;
    let historical = session.view();
    submit(&session, &historical)?;
    let failed_read = reads.recv_timeout(TIMEOUT).unwrap();
    let inactive = session.view();
    failed_read
        .send(Err(concat!(
            "Long directory error which should not change field geometry. ",
            "It is intentionally much wider than this viewport."
        )))
        .unwrap();
    let failed = until(&session, &updates, |status| {
        matches!(status, Status::Failed { .. })
    });

    for (width, joined) in [
        (254.0, false),
        (399.0, false),
        (400.0, false),
        (401.0, false),
        (860.0, true),
    ] {
        let ctx = egui::Context::default();
        let mut bindings = Bindings::default();
        let mut baseline = None;
        for (index, view) in [
            &missing,
            &pending,
            &ready,
            &historical,
            &inactive,
            &failed,
            &ready,
        ]
        .into_iter()
        .enumerate()
        {
            let mut geometry = Vec::new();
            let _ = ctx.run_ui(input(width, index as f64 * 0.21, vec![]), |ui| {
                let mut frame = bindings.frame(view);
                let model = view.model();
                let editors = |ui: &mut Ui, frame: &mut Frame<'_, TestModel>| {
                    let mut editor = frame.bind(ui, model.input).unwrap();
                    if index == 6 {
                        editor.set_draft(32_u32);
                    }
                    let mut proposal = editor
                        .draft::<u32>()
                        .copied()
                        .unwrap_or(*editor.committed());
                    let slider = ui
                        .push_id(editor.id(), |ui| {
                            ui.add(egui::Slider::new(&mut proposal, 1..=99).fixed_decimals(0))
                        })
                        .inner;
                    let selector = ModelUi::new(ui, frame, None, &TEST_FILES)
                        .param_editor(model.selected)
                        .label("Department")
                        .select_from(model.choices, Clone::clone, ToString::to_string)
                        .unwrap();
                    assert_eq!(selector.enabled(), matches!(index, 2 | 6));
                    [slider.rect, selector.rect]
                };
                let section = |ui: &mut Ui, frame: &mut Frame<'_, TestModel>| {
                    let mut coherent = false;
                    ModelUi::new(ui, frame, None, &TEST_FILES).show_when_ready_with(
                        (model.choices, model.count),
                        30.0,
                        |ui, state| state.show(ui),
                        |ui, (choices, count)| {
                            coherent = true;
                            assert_eq!(choices.len(), *count);
                            ui.label("Coherent choices and count");
                        },
                    );
                    assert_eq!(coherent, matches!(index, 2 | 6));
                    ui.label("Next field").rect
                };
                if joined {
                    ui.columns(2, |columns| {
                        geometry.extend(editors(&mut columns[0], &mut frame));
                        geometry.push(section(&mut columns[1], &mut frame));
                    });
                } else {
                    geometry.extend(editors(ui, &mut frame));
                    geometry.push(section(ui, &mut frame));
                }
            });
            if let Some(baseline) = &baseline {
                for (observed, expected) in geometry.iter().zip(baseline) {
                    let expected: &egui::Rect = expected;
                    assert!(
                        observed.min.distance(expected.min) <= 1.0,
                        "{width}px, case {index}: {observed:?} vs {expected:?}"
                    );
                    assert!(
                        observed.max.distance(expected.max) <= 1.0,
                        "{width}px, case {index}: {observed:?} vs {expected:?}"
                    );
                }
            } else {
                baseline = Some(geometry);
            }
        }
    }
    Ok(())
}

#[path = "tests_model_ui.rs"]
mod model_ui;
