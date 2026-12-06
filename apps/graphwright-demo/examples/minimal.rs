use eframe::egui;
use graphwright::{Engine, module};
use graphwright_egui::Host;

module! {
    Model() {
        pub param headcount: u32 = 8;
        pub param budget: u32 = 1200;
        pub node allocation: u64 = allocate(headcount, budget);
    }
}

fn allocate(headcount: &u32, budget: &u32) -> u64 {
    u64::from(*headcount) * u64::from(*budget)
}

fn main() -> eframe::Result {
    let mut host = None;
    eframe::run_ui_native("Minimal Graphwright", Default::default(), move |ui, _| {
        let host = host.get_or_insert_with(|| {
            Host::<Model>::configured(Engine::new(), || ())
                .build(ui.ctx())
                .expect("valid model")
        });
        host.show(ui, |gw| {
            let model = gw.model();
            gw.with_ui(
                |ui, render| egui::ScrollArea::vertical().show(ui, |ui| render(ui)),
                |gw| {
                    gw.params((model.headcount, model.budget));
                    gw.value(model.allocation);
                },
            );
        });
    })
}
