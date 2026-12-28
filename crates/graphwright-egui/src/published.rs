//! Shared rendering for live model views and saved publications.
use crate::{
    ModelUi,
    session::{
        ResultView, Status,
        core::{
            ModelDefinition, ModuleId, NodeId, PublishedShape as Shape, PublishedValue as Value,
            Result,
        },
    },
};
use egui::{CollapsingHeader, Ui};

impl<'view, M: ModelDefinition> ModelUi<'view, M> {
    /// Demand one user-selected result, preserving per-node status and provenance.
    pub fn request_published(&self, id: &NodeId) -> Result<ResultView<'view, Value>> {
        self.state.borrow_mut().demand.request_published(id)?;
        self.view.published_result(id)
    }

    /// Show this module's results in declaration order. Call inside an open
    /// panel to defer the panel's requests until it is visible.
    pub fn show_published(&self, ui: &mut Ui, module: &ModuleId) {
        let graph = self.view.scenario().graph();
        let ids = match graph.published(module) {
            Ok(ids) => ids,
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                return;
            }
        };
        for id in ids {
            let node = &graph.description().nodes[id];
            let label = if &node.module != module {
                &node.path
            } else if let Some(param) = &node.param {
                &param.label
            } else {
                &node.label
            };
            ui.push_id((self.view.token().generation, module, id), |ui| match self
                .request_published(id)
            {
                Ok(result) => match result.status {
                    Status::Ready(value) => {
                        show_published_value(
                            ui,
                            label,
                            node.published_shape.as_ref().unwrap(),
                            value,
                        );
                    }
                    Status::Failed { message, .. } => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(label);
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                message.unwrap_or("Unavailable"),
                            );
                            if ui.button("Retry").clicked()
                                && let Err(error) =
                                    self.state.borrow_mut().retries.request_published(id)
                            {
                                ui.label(error.to_string());
                            }
                        });
                    }
                    _ => {
                        ui.weak(format!("{label} …"));
                    }
                },
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, format!("{label} — {error}"));
                }
            });
        }
    }
}

/// Render a published tree. Call inside a stable node-specific UI scope.
pub fn show_published_value(ui: &mut Ui, label: &str, shape: &Shape, value: &Value) {
    if let Shape::Optional(inner) = shape {
        return show_published_value(ui, label, inner, value);
    }
    match (shape, value) {
        (Shape::Record(fields), Value::Record(values)) if !fields.is_empty() => {
            CollapsingHeader::new(label)
                .id_salt("record")
                .show(ui, |ui| {
                    for (key, value) in values {
                        if let Some(field) = fields.iter().find(|f| f.key == *key) {
                            ui.push_id(key, |ui| {
                                show_published_value(ui, &field.label, &field.shape, value)
                            });
                        }
                    }
                });
        }
        (Shape::Union(variants), Value::Variant(key, payload)) => {
            if let Some(variant) = variants.iter().find(|f| f.key == *key) {
                let title = format!("{label} · {}", variant.label);
                if matches!(payload.as_ref(), Value::Record(fields) if fields.is_empty()) {
                    ui.label(title);
                } else {
                    ui.push_id(key, |ui| {
                        show_published_value(ui, &title, &variant.shape, payload)
                    });
                }
            }
        }
        (Shape::Collection(inner), Value::Collection(items)) => {
            sequence(ui, label, items.len(), |ui, i| {
                let (key, item) = &items[i];
                ui.push_id(key, |ui| show_published_value(ui, key, inner, item));
            });
        }
        (Shape::Series(inner), Value::Series(items)) => {
            sequence(ui, label, items.len(), |ui, i| {
                ui.push_id(i, |ui| {
                    show_published_value(ui, &i.to_string(), inner, &items[i])
                });
            });
        }
        _ => {
            ui.horizontal_wrapped(|ui| {
                ui.label(label);
                ui.strong(value.to_string());
            });
        }
    }
}

fn sequence(ui: &mut Ui, label: &str, count: usize, mut show: impl FnMut(&mut Ui, usize)) {
    const PAGE: usize = 50;
    CollapsingHeader::new(format!("{label} ({count})"))
        .id_salt("sequence")
        .show(ui, |ui| {
            let mut start = 0;
            if count > PAGE {
                let id = ui.id().with("page");
                let last = (count - 1) / PAGE;
                let mut page = ui
                    .data(|d| d.get_temp::<usize>(id))
                    .unwrap_or_default()
                    .min(last);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(page > 0, egui::Button::new("Previous"))
                        .clicked()
                    {
                        page -= 1;
                    }
                    ui.label(format!("{} / {}", page + 1, last + 1));
                    if ui
                        .add_enabled(page < last, egui::Button::new("Next"))
                        .clicked()
                    {
                        page += 1;
                    }
                });
                ui.data_mut(|d| d.insert_temp(id, page));
                start = page * PAGE;
            }
            for i in start..(start + PAGE).min(count) {
                show(ui, i);
            }
        });
}
