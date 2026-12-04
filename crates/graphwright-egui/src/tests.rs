use super::*;
use session::core::{Engine, ExecutionContext, GraphBuilder, graph::NodeOptions};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(5);

type Reply = Sender<std::result::Result<Vec<String>, &'static str>>;
struct Reader(Sender<Reply>);

struct TestModel {
    input: Param<u32>,
    selected: Param<String>,
    choices: Node<Vec<String>>,
    count: Node<usize>,
}

impl ModelDefinition for TestModel {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let root = builder.root("sample", "sample", "egui-layout-test")?;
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
        let count = builder.reserve(&root, "count", "count", NodeOptions::new("count@1"))?;
        let reader = builder.context().resource::<Reader>()?;
        builder.try_define(choices, (), move || {
            let (send, receive) = mpsc::channel();
            reader.0.send(send).map_err(|_| "reader disconnected")?;
            receive
                .recv_timeout(TIMEOUT)
                .map_err(|_| "reader timed out")?
        })?;
        builder.define(count, (choices,), Vec::len)?;
        Ok(Self {
            input,
            selected,
            choices,
            count,
        })
    }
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
        frame.text(ui, "main", "Headcount", model.input);
        positions[0] = ui.cursor().min;
        ui.scope(|ui| {
            ui.set_width(254.0);
            frame.text(ui, "sidebar", "Headcount", model.input);
            positions[1] = ui.cursor().min;
        });
        frame.selector(
            ui,
            "department",
            "Department",
            model.selected,
            model.choices,
        );
        positions[2] = ui.cursor().min;
        frame.value(ui, "Group allocation", model.count, ToString::to_string);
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
    let initial = engine.create::<TestModel>(())?;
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
        matches!(status, Status::Running)
    });
    assert_eq!(layout(&ctx, &mut bindings, &running), before);

    first.send(Ok(vec!["finance".into()])).unwrap();
    let ready = until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    assert_eq!(layout(&ctx, &mut bindings, &ready), before);

    let input = ready.scenario().graph().node_id(ready.model().input)?;
    for control in bindings
        .controls
        .values_mut()
        .filter(|control| &control.node == input)
    {
        control.draft = Some("invalid".into());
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
