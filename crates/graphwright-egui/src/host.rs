use crate::{Bindings, Frame, FrameWork, ModelUi};
use egui::{Context, Ui, ViewportId};
use graphwright_session::{
    Session, View,
    core::{Engine, ModelDefinition, Result, Scenario, persistence::ScenarioArtifact},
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
    files: FileActions<M>,
}

type Factory<M> = dyn Fn(&Engine) -> Result<Scenario<M>> + Send + Sync;
type Restore<M> = dyn Fn(&Engine, &ScenarioArtifact) -> Result<Scenario<M>> + Send + Sync;

pub(crate) struct FileActions<M: ModelDefinition> {
    pub(crate) new: Option<Arc<Factory<M>>>,
    pub(crate) open: Option<Arc<Restore<M>>>,
}

/// Prepare the initial model and supply the same factory for New.
pub struct HostBuilder<M: ModelDefinition> {
    engine: Engine,
    factory: Arc<Factory<M>>,
    restore: Option<Arc<Restore<M>>>,
}

impl<M: ModelDefinition + Send + Sync + 'static> HostBuilder<M>
where
    M::Config: Send + Sync + 'static,
{
    /// Customize artifact restoration, for example to run explicit migrations.
    pub fn open_with(
        mut self,
        restore: impl Fn(&Engine, &ScenarioArtifact) -> Result<Scenario<M>> + Send + Sync + 'static,
    ) -> Self {
        self.restore = Some(Arc::new(restore));
        self
    }

    pub fn build(self, ctx: &Context) -> Result<Host<M>> {
        let scenario = (self.factory)(&self.engine)?;
        let mut host = Host::new(ctx, self.engine, scenario)?;
        host.files = FileActions {
            new: Some(self.factory),
            open: self.restore,
        };
        Ok(host)
    }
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
    /// Build a host from a factory using the supplied engine and resources.
    pub fn builder(
        engine: Engine,
        factory: impl Fn(&Engine) -> Result<Scenario<M>> + Send + Sync + 'static,
    ) -> HostBuilder<M> {
        HostBuilder {
            engine,
            factory: Arc::new(factory),
            restore: None,
        }
    }

    /// Build a host whose initial and New scenarios use this configuration factory.
    pub fn configured(
        engine: Engine,
        config: impl Fn() -> M::Config + Send + Sync + 'static,
    ) -> HostBuilder<M>
    where
        M::Config: Clone,
    {
        Self::builder(engine, move |engine| engine.create::<M>(config()))
    }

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
            files: FileActions {
                new: None,
                open: None,
            },
        })
    }

    pub fn session(&self) -> &Session<M> {
        &self.session
    }

    /// Render native UI, bindings and commands against a single captured view.
    pub fn show(&self, ui: &mut Ui, render: impl FnOnce(&mut ModelUi<'_, '_, '_, M>)) {
        self.render(ui, |ui, _, frame, notice| {
            render(&mut ModelUi::new(ui, frame, notice, &self.files));
        });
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
