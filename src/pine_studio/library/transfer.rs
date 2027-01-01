//! Folder chooser, background work and completion notice for indicator transfers.

use super::super::PineStudio;
use crate::i18n::tr;
use crate::service::system::file_dialog;
use crate::service::work_queue::{Pending, SNAPSHOTS};
use crate::store::scripts::preview_inputs::InputsStore;
use crate::store::scripts::transfer::{Exported, Imported};
use crate::ui::{icons::Icon, kit, theme};
use eframe::egui;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Direction {
    Import,
    Export,
}

impl Direction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Import => tr!("Import Indicators…"),
            Self::Export => tr!("Export Indicators…"),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Import => Icon::Download,
            Self::Export => Icon::ShareUp,
        }
    }
}

enum Outcome {
    Exported(Option<Exported>),
    Imported(Imported),
}

type JobResult = Result<Option<Outcome>, String>;

#[derive(Default)]
pub(in crate::pine_studio) struct Transfer {
    job: Option<Pending<JobResult>>,
    notice: Option<Outcome>,
}

impl Transfer {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
}

impl PineStudio {
    pub(in crate::pine_studio) fn start_indicator_transfer(
        &mut self,
        ctx: &egui::Context,
        direction: Direction,
    ) {
        if self.transfer.busy() {
            return;
        }
        let Some(mut scripts) = self.script_store.as_ref().map(|store| store.reopen()) else {
            return;
        };
        let shared = self.shared.clone();
        self.preview.flush_inputs();
        let inputs_path = super::super::preview::inputs_path();
        self.picker.close();
        self.transfer.job = Some(SNAPSHOTS.start(Some(ctx.into()), move || {
            let prompt = match direction {
                Direction::Import => tr!("Choose the folder to import indicators from"),
                Direction::Export => tr!("Choose where to export indicators"),
            };
            let Some(folder) = file_dialog::choose_folder(prompt)? else {
                return Ok(None);
            };
            let mut inputs = InputsStore::open(inputs_path);
            match direction {
                Direction::Import => scripts
                    .import_indicators(&folder, &shared, &mut inputs)
                    .map(Outcome::Imported),
                Direction::Export => scripts
                    .export_indicators(&folder, &shared, &inputs)
                    .map(Outcome::Exported),
            }
            .map(Some)
            .map_err(|error| error.to_string())
        }));
    }

    pub(in crate::pine_studio) fn poll_indicator_transfer(&mut self, ctx: &egui::Context) {
        let Some(result) = self.transfer.job.as_mut().and_then(|job| {
            job.poll_or(|| Err(tr!("The indicator transfer was interrupted.").to_owned()))
        }) else {
            return;
        };
        self.transfer.job = None;
        if matches!(&result, Ok(Some(Outcome::Imported(_))) | Err(_)) {
            self.refresh();
        }
        match result {
            Ok(outcome) => self.transfer.notice = outcome,
            Err(error) => {
                self.error = Some(tr!(
                    "Could not transfer indicators ({error}).",
                    error = error
                ));
            }
        }
        ctx.request_repaint();
    }

    pub(in crate::pine_studio) fn indicator_transfer_notice(&mut self, ctx: &egui::Context) {
        let Some(outcome) = self.transfer.notice.as_ref() else {
            return;
        };
        let (direction, message) = match outcome {
            Outcome::Exported(Some(exported)) => (
                Direction::Export,
                tr!(
                    "Indicators exported ({count}).\n{folder}",
                    count = exported.indicators,
                    folder = exported.folder.display()
                ),
            ),
            Outcome::Exported(None) => (
                Direction::Export,
                tr!("There are no saved indicators to export.").to_owned(),
            ),
            Outcome::Imported(imported) => (
                Direction::Import,
                if imported.added + imported.existing == 0 {
                    tr!("This folder has no indicators or Pine libraries.").to_owned()
                } else {
                    tr!(
                        "Scripts imported ({added}). Already in your library ({existing}).",
                        added = imported.added,
                        existing = imported.existing
                    )
                },
            ),
        };
        if kit::notice(
            ctx,
            egui::Id::unique("pine-indicator-transfer-result"),
            &kit::Notice {
                icon: direction.icon(),
                tint: theme::text_secondary(),
                title: direction.label().trim_end_matches('…'),
                message: &message,
            },
        ) {
            self.transfer.notice = None;
        }
    }
}
