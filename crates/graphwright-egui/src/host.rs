use crate::{Bindings, Frame, FrameWork};
use egui::{Context, Ui, ViewportId};
use graphwright_session::{
    Session, View,
    core::{Engine, ModelDefinition, Result, Scenario},
};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Notice {
    pub message: String,
    pub error: bool,
}

/// Integrates a session into one egui viewport. Render once per pass.
/// A discarded pass keeps the original interactions, and the final pass
/// determines observation demand. The adapter submits after rendering.
pub struct Host<M: ModelDefinition> {
    session: Arc<Session<M>>,
    state: Arc<Mutex<Presentation<M>>>,
    viewport: ViewportId,
}

struct Presentation<M: ModelDefinition> {
    bindings: Bindings,
    capture: Option<Capture<M>>,
    notice: Option<Notice>,
}

struct Capture<M: ModelDefinition> {
    frame: u64,
    view: Arc<View<M>>,
    work: Option<FrameWork<M>>,
}

impl<M: ModelDefinition + Send + Sync + 'static> Host<M>
where
    M::Config: Send + Sync + 'static,
{
    pub fn new(ctx: &Context, engine: Engine, scenario: Scenario<M>) -> Result<Self> {
        let viewport = ctx.viewport_id();
        let repaint = ctx.clone();
        let session = Arc::new(Session::new(engine, scenario, move || {
            repaint.request_repaint_of(viewport)
        })?);
        let state = Arc::new(Mutex::new(Presentation {
            bindings: Bindings::default(),
            capture: None,
            notice: None,
        }));
        let weak_state = Arc::downgrade(&state);
        let weak_session = Arc::downgrade(&session);
        ctx.on_end_pass(
            "graphwright",
            Arc::new(move |ui| {
                let ctx = ui.ctx();
                if ctx.viewport_id() != viewport || ctx.will_discard() {
                    return;
                }
                let (Some(state), Some(session)) = (weak_state.upgrade(), weak_session.upgrade())
                else {
                    return;
                };
                let mut state = state.lock().expect("binding host lock poisoned");
                let Some(work) = state
                    .capture
                    .as_mut()
                    .filter(|capture| capture.frame == ctx.cumulative_frame_nr())
                    .and_then(|capture| capture.work.take())
                else {
                    return;
                };
                if session.view().token().generation != work.token.generation {
                    return;
                }
                let attempted = work.interacted();
                let notice = match work.apply(&session, &mut state.bindings) {
                    Ok(Some(message)) => Some(Notice {
                        message,
                        error: false,
                    }),
                    Ok(None) if attempted => None,
                    Ok(None) => return,
                    Err(error) => Some(Notice {
                        message: error.to_string(),
                        error: true,
                    }),
                };
                state.notice = notice;
                drop(state);
                ctx.request_repaint();
            }),
        );
        Ok(Self {
            session,
            state,
            viewport,
        })
    }

    pub fn session(&self) -> &Session<M> {
        &self.session
    }

    pub fn render(
        &self,
        ui: &mut Ui,
        render: impl FnOnce(&mut Ui, &View<M>, &mut Frame<'_, M>, Option<&Notice>),
    ) {
        debug_assert_eq!(ui.ctx().viewport_id(), self.viewport);
        let frame = ui.ctx().cumulative_frame_nr();
        let mut state = self.state.lock().expect("binding host lock poisoned");
        let Presentation {
            bindings,
            capture,
            notice,
        } = &mut *state;
        if let Some(captured) = capture.as_mut().filter(|captured| captured.frame == frame) {
            let mut pass = bindings.frame(&captured.view);
            render(ui, &captured.view, &mut pass, notice.as_ref());
            if let Some(work) = &mut captured.work {
                work.demand = pass.demand;
            }
        } else {
            let view = self.session.view();
            let mut pass = bindings.frame(&view);
            render(ui, &view, &mut pass, notice.as_ref());
            let (_, work) = pass.collect();
            *capture = Some(Capture {
                frame,
                view,
                work: Some(work),
            });
        }
    }
}
