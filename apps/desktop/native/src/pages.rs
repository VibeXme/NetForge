//! Settings and the browser link.

use eframe::egui::{Frame, ScrollArea, Ui, vec2};

use crate::gui::Gui;
use crate::kit::*;
use crate::{Answer, bridge};

fn page(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
        Frame::new().inner_margin(16).show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(640.0));
            add(ui);
        });
    });
}

impl Gui {
    pub fn settings_page(&mut self, ui: &mut Ui) {
        page(ui, |ui| {
            let p = self.prefs.clone();
            setting(ui, Some("Downloads at the same time"), "The others wait their turn.", 64.0, |ui| {
                const COUNTS: [usize; 7] = [1, 2, 3, 4, 5, 8, 10];
                if let Some(i) = select(ui, vec2(64.0, 32.0), Look::Number, &p.running.to_string(), "Downloads at the same time", true, &COUNTS.map(|n| n.to_string())) {
                    self.save_app(|p| p.running = COUNTS[i]);
                }
            });
            setting(ui, Some("Slow Mode"), "Holds all downloads back together, for calls and games.", 28.0, |ui| {
                if switch(ui, p.slow, "Slow Mode") {
                    self.save_app(|p| p.slow = !p.slow);
                }
            });
            setting(ui, Some("Speed in Slow Mode"), "", 288.0, |ui| {
                if let Some(rate) = cap_slider(ui, p.slow_rate, "Speed in Slow Mode") {
                    self.save_app(|p| p.slow_rate = if rate == 0 { 250_000_000 } else { rate });
                }
            });
            setting(ui, Some("Auto-Extract downloads"), "Unpacks an archive as soon as it is complete. You can choose otherwise in a download's details.", 28.0, |ui| {
                if switch(ui, p.auto_extract, "Auto-Extract downloads") {
                    self.save_app(|p| p.auto_extract = !p.auto_extract);
                }
            });
            setting(ui, Some("Delete the archive afterwards"), "Moves it to the Recycle Bin, but only if Auto-Extract found no fault in it.", 28.0, |ui| {
                if switch(ui, p.delete_archives, "Delete the archive afterwards") {
                    self.save_app(|p| p.delete_archives = !p.delete_archives);
                }
            });
            setting(ui, Some("Save space while unpacking"), "Frees each archive bit by bit, so the disk never holds both it and its files. The archive is gone afterwards.", 28.0, |ui| {
                if switch(ui, p.save_space, "Save space while unpacking") {
                    self.save_app(|p| p.save_space = !p.save_space);
                }
            });
            let about = concat!("Loads new versions from GitHub and installs them when you close NetForge. This is version ", env!("CARGO_PKG_VERSION"), ".");
            setting(ui, Some("Automatic updates"), about, 28.0, |ui| {
                if switch(ui, p.auto_update, "Automatic updates") {
                    self.save_app(|p| p.auto_update = !p.auto_update);
                }
            });
        });
    }

    pub fn bridge_page(&mut self, ui: &mut Ui) {
        let Some(b) = self.bridge.take() else { return };
        let mut change: Option<Answer<bridge::Status>> = None;
        page(ui, |ui| {
            ui.horizontal(|ui| {
                add_dot(ui, if b.seen.is_some() { OK } else { IDLE });
                match &b.seen {
                    Some(s) => t(format!("Last heard from {} at {}", s.browser, s.at.format("%H:%M:%S"))),
                    None => t("No browser has used the link since NetForge started."),
                }.show(ui);
            });
            ui.add_space(12.0);
            rule(ui);
            if let Some(p) = &b.problem {
                ui.add_space(12.0);
                t(p).color(BAD).select(ui);
                ui.add_space(12.0);
                rule(ui);
            }
            let installed = !b.installed.is_empty();
            let about = if installed { format!("Done for {}.", b.installed.join(", ")) } else { "Adds one entry for each browser to your Windows account. Administrator rights aren't needed.".into() };
            setting(ui, Some("1. Let browsers find NetForge"), &about, 136.0, |ui| {
                if button(if installed { "Disconnect" } else { "Connect browsers" }).show(ui) {
                    change = Some(if installed { bridge::uninstall(&self.app) } else { bridge::install(&self.app) });
                }
            });
            split(ui, 100.0, 12.0, |ui| {
                t("2. Add the extension").medium().show(ui);
                t("In Edge, Chrome or Brave, open the extensions page, turn on Developer mode, choose Load unpacked and pick this folder:").dim().wrap(ui);
                num(&b.folder).select(ui);
                t("In Firefox, open about:debugging, choose This Firefox, then Load Temporary Add-on, and pick manifest.json. Firefox forgets it when it closes.").dim().wrap(ui);
            }, |ui| {
                if button("Show folder").show(ui) {
                    self.settle(bridge::show_extension());
                }
            });
            rule(ui);
            ui.add_space(12.0);
            t("3. Download something").medium().show(ui);
            t("Files, magnet links and torrents now come here. Click the NetForge icon in the browser for videos, for all files on a page, and to turn it off for a site.").dim().wrap(ui);
        });
        self.bridge = Some(match change {
            Some(Ok(new)) => {
                self.problem.clear();
                new
            }
            Some(Err(e)) => {
                self.problem = e;
                b
            }
            None => b,
        });
    }
}
