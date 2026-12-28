//! Read-only viewer for saved Graphwright models and runs.

mod app;
mod canvas;
mod document;
mod inspector;
mod layout;
mod navigator;
mod results;
mod theme;

#[cfg(test)]
mod tests;

use app::Studio;
use eframe::egui;
use std::{path::PathBuf, process::ExitCode};

const USAGE: &str = "Usage
  graphwright-studio [RUN]
  graphwright-studio BASELINE CANDIDATE

Files are saved runs or graph descriptions in JSON. Write a run with
write_json(execution.archive(), file). Evaluate with Retention::All to
include intermediate values.";

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    if args.len() > 2
        || args
            .iter()
            .any(|arg| arg.to_string_lossy().starts_with('-'))
    {
        println!("{USAGE}");
        return ExitCode::from(u8::from(args.len() > 2));
    }
    let shown = eframe::run_native(
        "Graphwright Studio",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1440.0, 900.0])
                .with_min_inner_size([900.0, 560.0]),
            ..Default::default()
        },
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(Studio::open(&args)))
        }),
    );
    match shown {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
