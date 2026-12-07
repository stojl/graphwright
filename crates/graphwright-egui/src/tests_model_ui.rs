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
        pub node allocation: u32 = allocation(size);
    }
}

module! {
    CollectionModel(config config: Config) {
        pub module groups = for entry in config.groups {
            entry.collection_key() => Group(entry.into_value())
        };
        pub node total: u32 = total(groups[*].allocation);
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
            let collection = gw
                .collection(&model.groups, source())
                .with_standard_controls("Add group", str::to_owned, || 1);
            collection.show(gw, |gw, entry, actions| {
                if entry.key() != "a" {
                    return;
                }
                let id = gw.ui.unique_id();
                assert_eq!(row_id.replace(Some(id)).unwrap_or(id), id);
                let param = entry.module().size;
                let response = gw
                    .param_editor(param)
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
                gw.param_editor(param)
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
                assert_eq!(
                    actions.can_move(1),
                    expect_position + 1 < model.groups.len()
                );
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
                .with_entry(gw, "a", |gw, _, actions| actions.rename(gw, "Renamed"))
                .unwrap();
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
                .with_entry(gw, "b", |gw, _, actions| actions.remove(gw))
                .unwrap();
        });
    });
    assert_eq!(host.session().view().model().groups.len(), 1);
    let _ = ctx.run_ui(input(500.0, 0.10, vec![]), |ui| render(ui, 0, true, false));
    let active = host.session().view();
    let mut bindings = Bindings::default();
    let files = host::FileActions {
        new: None,
        open: None,
    };
    let _ = ctx.run_ui(input(500.0, 0.11, vec![]), |ui| {
        let mut frame = bindings.frame(&active);
        let mut gw = ModelUi::new(ui, &mut frame, None, &files);
        let stale = gw.collection(&moved.model().groups, source());
        assert!(
            !stale
                .add_button(&mut gw, "Add", str::to_owned, || 1)
                .enabled()
        );
        assert!(stale.entries().next().is_none());
        assert!(
            stale
                .with_entry(&mut gw, "a", |_, _, _| panic!("foreign member"))
                .is_none()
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
                gw.param_editor(model.budget)
                    .edit(|_, binding| binding.stage_write(value));
            }
            gw.show_when_ready_with(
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

static ALLOCATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn allocation(size: &u32) -> u32 {
    ALLOCATED.fetch_or(1 << size, Ordering::SeqCst);
    *size
}

fn total(values: &[&u32]) -> u32 {
    values.iter().map(|value| **value).sum()
}

#[test]
fn selected_entry_shares_the_traversal_scope_and_requests_results_on_render() -> Result<()> {
    let (updates_tx, updates) = mpsc::channel();
    let engine = Engine::new();
    let groups = KeyedList::try_from_entries([("a", "Alpha", 2), ("b", "Beta", 7)])?;
    let initial = engine.create::<CollectionModel>(Config {
        groups,
        unrelated: KeyedList::default(),
    })?;
    let session = Session::new(engine, initial, move || {
        let _ = updates_tx.send(());
    })?;
    let ctx = egui::Context::default();
    let files = host::FileActions {
        new: None,
        open: None,
    };
    let mut bindings = Bindings::default();
    let mut run =
        |view: &session::View<CollectionModel>,
         time,
         draw: &mut dyn FnMut(&mut ModelUi<'_, '_, '_, CollectionModel>)| {
            let mut result = Ok(());
            let _ = ctx.run_ui(input(500.0, time, vec![]), |ui| {
                let mut frame = bindings.frame(view);
                draw(&mut ModelUi::new(ui, &mut frame, None, &files));
                result = frame.finish(&session);
            });
            result
        };
    let view = session.view();
    let row_id = Cell::new(None);
    run(&view, 0.0, &mut |gw| {
        let groups = gw.collection(&gw.model().groups, source());
        let before = gw.ui.next_auto_id();
        assert_eq!(
            groups
                .entries()
                .map(|entry| (entry.key(), entry.name()))
                .collect::<Vec<_>>(),
            [("a", "Alpha"), ("b", "Beta")],
        );
        assert_eq!(groups.entry("b").unwrap().position(), 1);
        assert!(
            groups
                .with_entry(gw, "missing", |_, _, _| panic!("unexpected callback"))
                .is_none()
        );
        assert_eq!(gw.ui.next_auto_id(), before);
        {
            let _widget = gw.result_widget(gw.model().total);
        }
        assert!(gw.frame.demand.is_empty());
        let answer = groups.with_entry(gw, "b", |gw, entry, actions| {
            assert_eq!(entry.key(), "b");
            assert!(actions.can_move(-1));
            assert!(!actions.can_move(1));
            row_id.set(Some(gw.ui.unique_id()));
            gw.result_widget(entry.module().allocation)
                .show_formatted(u32::to_string);
            42
        });
        assert_eq!(answer, Some(42));
    })?;

    let wait = |target: Node<u32>| -> Result<u32> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let view = session.view();
            if let Some(value) = view.result(target)?.current() {
                return Ok(*value);
            }
            updates
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
        }
    };
    assert_eq!(wait(view.model().groups.get("b")?.allocation)?, 7);
    assert_eq!(ALLOCATED.load(Ordering::SeqCst), 1 << 7);
    assert!(matches!(
        session
            .view()
            .result(view.model().groups.get("a")?.allocation)?
            .status,
        Status::Missing
    ));

    run(&session.view(), 0.01, &mut |gw| {
        let groups = gw.collection(&gw.model().groups, source());
        groups.for_each_entry(gw, |gw, entry, _| {
            if entry.key() == "b" {
                assert_eq!(Some(gw.ui.unique_id()), row_id.get());
            }
        });
        gw.result_widget(gw.model().total)
            .show_formatted(u32::to_string);
    })?;
    assert_eq!(wait(view.model().total)?, 9);
    assert_eq!(ALLOCATED.load(Ordering::SeqCst), (1 << 2) | (1 << 7));

    run(&session.view(), 0.02, &mut |gw| {
        let groups = gw.collection(&gw.model().groups, source());
        groups
            .with_entry(gw, "b", |gw, _, actions| actions.move_by(gw, -1))
            .unwrap();
    })?;
    let moved = session.view();
    run(&moved, 0.03, &mut |gw| {
        let groups = gw.collection(&gw.model().groups, source());
        groups
            .with_entry(gw, "b", |gw, entry, actions| {
                assert_eq!(entry.position(), 0);
                assert_eq!(Some(gw.ui.unique_id()), row_id.get());
                actions.rename(gw, "Renamed");
            })
            .unwrap();
    })?;
    run(&session.view(), 0.04, &mut |gw| {
        let groups = gw.collection(&gw.model().groups, source());
        groups
            .with_entry(gw, "b", |gw, entry, actions| {
                assert_eq!(entry.name(), "Renamed");
                assert_eq!(Some(gw.ui.unique_id()), row_id.get());
                actions.remove(gw);
            })
            .unwrap();
    })?;
    run(&session.view(), 0.05, &mut |gw| {
        let groups = gw.collection(&gw.model().groups, source());
        assert!(
            groups
                .with_entry(gw, "b", |_, _, _| panic!("removed"))
                .is_none()
        );
        assert_eq!(groups.entries().next().unwrap().key(), "a");
    })?;
    Ok(())
}

#[test]
fn selective_collection_checks_captured_view_and_configuration_source() -> Result<()> {
    let groups = KeyedList::try_from_entries([("a", "Alpha", 2)])?;
    let engine = Engine::new();
    let scenario = engine.create::<CollectionModel>(Config {
        groups,
        unrelated: KeyedList::default(),
    })?;
    let session = Session::new(engine, scenario, || {})?;
    let original = session.view();
    let size = original.model().groups.get("a")?.size;
    session.edit(original.token(), |tx| tx.set(size, 3))?;
    let changed = session.view();
    assert_eq!(original.token().graph, changed.token().graph);
    assert_ne!(original.token(), changed.token());

    let ctx = egui::Context::default();
    let files = host::FileActions {
        new: None,
        open: None,
    };
    let mut bindings = Bindings::default();
    let mut original_bindings = Bindings::default();
    let _ = ctx.run_ui(input(500.0, 0.0, vec![]), |ui| {
        let collection = {
            let mut frame = original_bindings.frame(&original);
            let mut gw = ModelUi::new(ui, &mut frame, None, &files);
            gw.collection(&gw.model().groups, source())
        };
        let mut frame = bindings.frame(&changed);
        let mut gw = ModelUi::new(ui, &mut frame, None, &files);
        assert!(
            collection
                .with_entry(&mut gw, "a", |_, _, _| panic!("stale"))
                .is_none()
        );
        assert!(matches!(frame.finish(&session), Err(Error::Conflict(_))));
    });

    let _ = ctx.run_ui(input(500.0, 0.01, vec![]), |ui| {
        let mut frame = bindings.frame(&changed);
        let mut gw = ModelUi::new(ui, &mut frame, None, &files);
        let wrong_source = ConfigCollection::new(
            (),
            |config: &Config, _| Ok(&config.unrelated),
            |config, _| Ok(&mut config.unrelated),
        );
        let collection = gw.collection(&gw.model().groups, wrong_source);
        assert_eq!(collection.entries().next().unwrap().name(), "Alpha");
        collection
            .with_entry(&mut gw, "a", |gw, entry, actions| {
                assert_eq!(entry.key(), "a");
                assert!(!actions.remove_button(gw, "Remove").enabled());
                actions.remove(gw);
            })
            .unwrap();
        assert!(matches!(frame.finish(&session), Err(Error::Conflict(_))));
    });
    assert_eq!(session.view().token(), changed.token());
    Ok(())
}
