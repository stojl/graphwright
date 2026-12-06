use super::*;
use session::core::{KeyedList, graph::Projection, module};
use std::cell::{Cell, RefCell};

#[derive(Clone)]
struct Config {
    groups: KeyedList<u32>,
    unrelated: KeyedList<u32>,
}

module! {
    Group(config initial: u32) {
        pub param size: u32 = initial;
    }
}

module! {
    CollectionModel(config config: Config) {
        pub module groups = for entry in config.groups {
            entry.collection_key() => Group(entry.into_value())
        };
    }
}

fn source() -> ConfigCollection<Config, u32, ()> {
    ConfigCollection::new(
        (),
        |config: &Config, _| Ok(&config.groups),
        |config, _| Ok(&mut config.groups),
    )
}

#[test]
fn structural_controls_preserve_focused_draft_and_reject_wrong_candidate() -> Result<()> {
    let engine = Engine::new();
    let groups = KeyedList::try_from_entries([("a", "Alpha", 2), ("b", "Beta", 7)])?;
    let ctx = egui::Context::default();
    let host = Host::new(
        &ctx,
        engine.clone(),
        engine.create::<CollectionModel>(Config {
            unrelated: groups.clone(),
            groups,
        })?,
    )?;
    let before = host.session().view();
    let original_module = before.model().groups.get("a")?.module_id().clone();
    let editor_id = Cell::new(None);
    let row_id = Cell::new(None);
    let button_id = Cell::new(None);
    let render = |ui: &mut Ui, expect_position, focus_editor: bool, discard: bool| {
        host.show(ui, |gw| {
            let model = gw.model();
            let collection =
                gw.collection(&model.groups, source())
                    .editable("Add group", str::to_owned, || 1);
            collection.show(gw, |gw, entry, actions| {
                if entry.key() != "a" {
                    return;
                }
                let id = gw.ui.unique_id();
                assert_eq!(row_id.replace(Some(id)).unwrap_or(id), id);
                let param = entry.module().size;
                let response = gw
                    .bind(param)
                    .edit(|ui, binding| {
                        let id = binding.id();
                        if editor_id.get().is_none() {
                            binding.set_draft("28".to_owned());
                            editor_id.set(Some(id));
                        }
                        assert_eq!(editor_id.get(), Some(id));
                        assert_eq!(entry.position(), expect_position);
                        assert_eq!(binding.committed(), &2);
                        assert_eq!(entry.module_id(), &original_module);
                        let mut text = binding.draft::<String>().unwrap().clone();
                        assert_eq!(text, "28");
                        ui.add(egui::TextEdit::singleline(&mut text).id(id))
                    })
                    .unwrap();
                gw.bind(param)
                    .placement("another editor")
                    .edit(|ui, binding| {
                        assert_ne!(Some(binding.id()), editor_id.get());
                        assert!(binding.draft::<String>().is_none());
                        assert_eq!(binding.committed(), &2);
                        let other = ui.button("Other control");
                        assert_eq!(
                            button_id.replace(Some(other.id)).unwrap_or(other.id),
                            other.id
                        );
                        if !focus_editor {
                            other.request_focus();
                        }
                    });
                // Keep focus after the move without requesting it a second time.
                if focus_editor && !response.has_focus() && expect_position == 0 && !discard {
                    response.request_focus();
                }
                assert_eq!(response.has_focus(), focus_editor);
                assert_eq!(actions.can_move(-1), expect_position == 1);
                assert_eq!(actions.can_move(1), expect_position == 0);
                actions.reorder_on_focus(gw, Some(&response));
                if discard {
                    gw.ui
                        .ctx()
                        .request_discard("exercise shortcut across passes");
                    assert_eq!(host.session().view().token(), before.token());
                }
            });
        });
    };
    let shortcut = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::ALT,
    };
    let _ = ctx.run_ui(input(500.0, 0.0, vec![]), |ui| render(ui, 0, false, false));
    let _ = ctx.run_ui(
        input(500.0, 0.01, vec![shortcut(egui::Key::ArrowDown)]),
        |ui| {
            render(ui, 0, false, false);
        },
    );
    assert_eq!(host.session().view().token(), before.token());
    let _ = ctx.run_ui(input(500.0, 0.02, vec![]), |ui| render(ui, 0, true, false));
    let _ = ctx.run_ui(
        input(500.0, 0.03, vec![shortcut(egui::Key::ArrowUp)]),
        |ui| {
            render(ui, 0, true, false);
            assert!(ui.input(|input| input.key_pressed(egui::Key::ArrowUp)));
        },
    );
    assert_eq!(host.session().view().token(), before.token());
    let output = ctx.run_ui(
        input(500.0, 0.04, vec![shortcut(egui::Key::ArrowDown)]),
        |ui| {
            render(ui, 0, true, true);
        },
    );
    assert_eq!(output.platform_output.num_completed_passes, 2);
    let _ = ctx.run_ui(input(500.0, 0.05, vec![]), |ui| render(ui, 1, true, false));
    let moved = host.session().view();
    assert_eq!(
        moved
            .model()
            .groups
            .iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        ["b", "a"]
    );

    let _ = ctx.run_ui(input(500.0, 0.06, vec![]), |ui| {
        host.show(ui, |gw| {
            let groups = &gw.model().groups;
            let source = ConfigCollection::new(
                (),
                |config: &Config, _| Ok(&config.groups),
                |config, _| Ok(&mut config.unrelated),
            );
            gw.collection(groups, source).add(gw, "Wrong list", 3);
        });
    });
    assert_eq!(host.session().view().token(), moved.token());
    let _ = ctx.run_ui(input(500.0, 0.07, vec![]), |ui| {
        host.show(ui, |gw| {
            assert!(gw.notice().is_some_and(
                    |notice| notice.error && notice.message.contains("does not match")
                ));
            let groups = &gw.model().groups;
            let edit = gw.collection(groups, source());
            edit.add(gw, "First proposal", 3);
            edit.add(gw, "Second proposal", 4);
        });
    });
    assert_eq!(host.session().view().token(), moved.token());
    let _ = ctx.run_ui(input(500.0, 0.08, vec![]), |ui| {
        host.show(ui, |gw| {
            assert!(gw.notice().is_some_and(
                |notice| notice.error && notice.message.contains("one structural action")
            ));
            let groups = &gw.model().groups;
            gw.collection(groups, source())
                .rows(gw, |gw, entry, actions| {
                    if entry.key() == "a" {
                        actions.rename(gw, "Renamed");
                    }
                });
        });
    });
    let renamed = host.session().view();
    let entries: Vec<_> = renamed
        .model()
        .groups
        .entries(renamed.scenario().graph())?
        .collect();
    assert_eq!(
        (entries[1].name(), entries[1].module_id()),
        ("Renamed", &original_module)
    );
    let _ = ctx.run_ui(input(500.0, 0.09, vec![]), |ui| {
        host.show(ui, |gw| {
            let groups = &gw.model().groups;
            gw.collection(groups, source())
                .rows(gw, |gw, entry, actions| {
                    if entry.key() == "b" {
                        actions.remove(gw);
                    }
                });
        });
    });
    assert_eq!(host.session().view().model().groups.len(), 1);
    let active = host.session().view();
    let mut bindings = Bindings::default();
    let files = host::FileActions {
        new: None,
        open: None,
    };
    let _ = ctx.run_ui(input(500.0, 0.10, vec![]), |ui| {
        let mut frame = bindings.frame(&active);
        let mut gw = ModelUi::new(ui, &mut frame, None, &files);
        let stale = gw.collection(&moved.model().groups, source());
        assert!(
            !stale
                .add_button(&mut gw, "Add", str::to_owned, || 1)
                .enabled()
        );
        assert!(matches!(
            frame.finish(host.session()),
            Err(Error::ForeignHandle { .. })
        ));
    });
    assert_eq!(host.session().view().token(), active.token());
    Ok(())
}

#[test]
fn tuple_inputs_and_projected_controls_share_captured_demand() -> Result<()> {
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
    let files = host::FileActions {
        new: None,
        open: None,
    };
    let retry = Cell::new(egui::Pos2::ZERO);
    let refresh = Cell::new(egui::Pos2::ZERO);
    let observed = RefCell::new(None);
    let edit_budget = Cell::new(None);
    let stale_view = RefCell::new(None);
    let outcome = RefCell::new(Ok(()));
    let mut draw = |time, events| {
        let view = stale_view
            .borrow()
            .clone()
            .unwrap_or_else(|| session.view());
        let _ = ctx.run_ui(input(500.0, time, events), |ui| {
            let mut pass = bindings.frame(&view);
            let mut gw = ModelUi::new(ui, &mut pass, None, &files);
            let model = gw.model();
            let projected =
                Projection::new([("a".into(), model.choices), ("b".into(), model.choices)]);
            let empty = Projection::<Vec<String>>::new([]);
            assert!(!gw.retry_button("No targets", &empty).enabled());
            assert!(!gw.refresh_button("No targets", &empty).enabled());
            let refresh_response = gw.refresh_button("Refresh", &projected);
            refresh.set(refresh_response.rect.center());
            let response = gw.retry_button("Retry", &projected);
            retry.set(response.rect.center());
            assert_eq!(
                response.enabled(),
                view.result(model.choices).unwrap().diagnostic().is_some()
            );
            if (response.clicked() || refresh_response.clicked())
                && let Some(value) = edit_budget.get()
            {
                gw.bind(model.budget)
                    .edit(|_, binding| binding.apply(value));
            }
            gw.show_with(
                (model.choices, model.count, model.budget, model.choices),
                32.0,
                |_, placeholder| {
                    *observed.borrow_mut() = Some(match placeholder {
                        Placeholder::Failed(_) => "failed",
                        Placeholder::Pending => "pending",
                    });
                },
                |_, (choices, count, budget, repeated)| {
                    assert_eq!(choices.len(), *count);
                    assert!(std::ptr::eq(choices, repeated));
                    assert_eq!(budget, view.get(model.budget).unwrap());
                    *observed.borrow_mut() = Some("current");
                },
            );
            *outcome.borrow_mut() = pass.finish(&session);
        });
    };
    draw(0.0, vec![]);
    assert_eq!(*observed.borrow(), Some("pending"));
    let first = reads.recv_timeout(TIMEOUT).unwrap();
    draw(0.02, vec![]);
    assert_eq!(*observed.borrow(), Some("pending"));
    assert!(reads.try_recv().is_err());
    first.send(Err("offline")).unwrap();
    let failed = until(&session, &updates, |status| {
        matches!(status, Status::Failed { .. })
    });
    draw(0.03, vec![]);
    assert_eq!(*observed.borrow(), Some("failed"));

    let click = |position| {
        [
            vec![egui::Event::PointerMoved(position), pointer(position, true)],
            vec![pointer(position, false)],
        ]
    };
    let [press, release] = click(retry.get());
    edit_budget.set(Some(2000));
    draw(0.04, press);
    draw(0.05, release);
    let edited = session.view();
    assert_ne!(edited.token(), failed.token());
    assert_eq!(edited.get(edited.model().budget)?, &2000);
    assert!(reads.try_recv().is_err());
    assert!(matches!(
        edited.result(edited.model().choices)?.status,
        Status::Missing
    ));

    // The following frame collects demand for the new revision. Fail that
    // acquisition too so Retry can be tested independently of the edit.
    edit_budget.set(None);
    draw(0.06, vec![]);
    let after_edit = reads.recv_timeout(TIMEOUT).unwrap();
    after_edit.send(Err("still offline")).unwrap();
    until(&session, &updates, |status| {
        matches!(status, Status::Failed { .. })
    });
    draw(0.07, vec![]);
    let [press, release] = click(retry.get());
    draw(0.08, press);
    draw(0.09, release);
    let retried = session.view();
    assert_eq!(retried.token(), edited.token());
    let second = reads.recv_timeout(TIMEOUT).unwrap();
    assert!(reads.try_recv().is_err());
    second.send(Ok(vec!["finance".into()])).unwrap();
    let ready = until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    // Retry affects only its selected target. A separately observed dependent
    // can still hold its captured blocked outcome.
    let mut count_retry = ready.demand();
    count_retry.request(ready.model().count)?;
    session.retry(count_retry)?;
    let deadline = Instant::now() + TIMEOUT;
    while session
        .view()
        .result(ready.model().count)?
        .current()
        .is_none()
    {
        updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    draw(0.10, vec![]);
    assert_eq!(*observed.borrow(), Some("current"));

    let [press, release] = click(refresh.get());
    edit_budget.set(Some(2100));
    draw(0.11, press);
    draw(0.12, release);
    let refreshed = session.view();
    assert_ne!(refreshed.token(), ready.token());
    assert_eq!(refreshed.get(refreshed.model().budget)?, &2100);
    let result = refreshed.result(refreshed.model().choices)?;
    assert_eq!(
        result.outdated.as_ref().map(|old| &old.value[..]),
        Some(&["finance".to_owned()][..])
    );
    draw(0.13, vec![]);
    assert_eq!(*observed.borrow(), Some("pending"));
    let third = reads.recv_timeout(TIMEOUT).unwrap();
    assert!(reads.try_recv().is_err());
    third.send(Ok(vec!["engineering".into()])).unwrap();
    let latest = until(&session, &updates, |status| {
        matches!(status, Status::Ready(_))
    });
    let before_occurrence = ready
        .result(ready.model().choices)?
        .provenance
        .unwrap()
        .value_revision;
    let refreshed_occurrence = latest
        .result(latest.model().choices)?
        .provenance
        .unwrap()
        .value_revision;
    assert_ne!(before_occurrence, refreshed_occurrence);

    *stale_view.borrow_mut() = Some(ready);
    edit_budget.set(None);
    let [press, release] = click(refresh.get());
    draw(0.14, press);
    draw(0.15, release);
    assert!(matches!(&*outcome.borrow(), Err(Error::Conflict(_))));
    assert_eq!(session.view().token(), latest.token());
    Ok(())
}
