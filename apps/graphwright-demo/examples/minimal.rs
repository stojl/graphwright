use eframe::egui;
use graphwright::module;
use graphwright_egui::Host;

module! {
    Model() {
        pub param headcount: u32 = 8;
        pub param budget: u32 = 1200;
        node allocation: u64 = allocate(headcount, budget);
        publish { allocation }
    }
}

fn allocate(headcount: &u32, budget: &u32) -> u64 {
    u64::from(*headcount) * u64::from(*budget)
}

fn main() -> eframe::Result {
    let mut host = None;
    eframe::run_ui_native("Minimal Graphwright", Default::default(), move |ui, _| {
        let host = host
            .get_or_insert_with(|| Host::<Model>::with_defaults(ui.ctx()).expect("valid model"));
        host.show(ui, |ui, gw| {
            let model = gw.model();
            egui::ScrollArea::vertical().show(ui, |ui| {
                gw.text(ui, model.headcount);
                gw.text(ui, model.budget);
                gw.show_published(ui, model.module_id());
            });
        });
    })
}
