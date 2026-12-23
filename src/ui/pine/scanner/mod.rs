//! The Pine Scanner spreadsheet view. It renders a host snapshot and emits configuration edits;
//! candle fetching and Pine execution remain in `host::pine::scanner`.

use crate::host::pine::scanner::{ArrowDirection, ScannerCell, ScannerHost};
use crate::i18n::tr;
use crate::model::pine::instance::StoredInput;
use crate::model::pine::scanner::{Column, ConfigIssue, ProfileId};
use crate::ui::chart::symbol_picker::{Env as PickerEnv, Output as PickerOutput, SymbolPicker};
use crate::ui::icons::Icon;
use crate::ui::kit::{self, bar};
use crate::ui::theme as ui_theme;
use degenview_market_core::{InstrumentId, Timeframe};
use degenview_pine::compiler::program::InputValue;
use degenview_pine::inputs::values::{InputValues, apply_edit};
use degenview_pine::runtime::scanner::PineSource;
use eframe::egui::{self, Align, Id, Layout, Ui, vec2};

const INSTRUMENT_WIDTH: f32 = 190.0;
const COLUMN_WIDTH: f32 = 190.0;
const ROW_HEIGHT: f32 = 42.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BarAction {
    AddInstrument,
    Refresh,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScannerAction {
    OpenAlpacaSettings,
    OpenOandaSettings,
    OpenTiingoSettings,
}

/// Draw the scanner tab.
pub fn show(
    ui: &mut Ui,
    host: &mut ScannerHost,
    picker: &mut SymbolPicker,
    notice: &mut Option<String>,
) -> Vec<ScannerAction> {
    let mut actions = Vec::new();
    let panel_id = Id::unique(("pine-scanner-bar", host.id()));
    egui::Panel::top(panel_id)
        .exact_size(bar::HEIGHT)
        .frame(egui::Frame::new().fill(ui_theme::chrome()))
        .show(ui, |ui| {
            let left: [bar::Item<BarAction, ()>; 2] = [
                bar::Item::Button(
                    bar::Button::new("scanner-add-instrument", tr!("Add"))
                        .icon(Icon::Magnifier)
                        .on_click(BarAction::AddInstrument),
                ),
                bar::Item::Button(
                    bar::Button::new("refresh-scanner", tr!("Refresh"))
                        .icon(Icon::Repeat)
                        .on_click(BarAction::Refresh),
                ),
            ];
            let actions = bar::show(ui, &left, &[], |_, _, _, _| {});
            for action in actions {
                match action {
                    BarAction::AddInstrument => picker.open_add(),
                    BarAction::Refresh => host.refresh(ui.ctx()),
                }
            }
        });

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.label(tr!("Timeframe"));
        timeframe_picker(ui, host);
    });
    if let Some(notice) = notice {
        ui.label(kit::text(
            notice.as_str(),
            kit::size::CAPTION,
            kit::REGULAR,
            kit::ORANGE,
        ));
    }
    ui.add_space(8.0);
    source_controls(ui, host);
    if !host.config_issues().is_empty() {
        ui.label(kit::text(
            tr!("Scanner settings need attention."),
            kit::size::CAPTION,
            kit::REGULAR,
            kit::ORANGE,
        ));
    }
    ui.add_space(8.0);
    input_profiles(ui, host);
    ui.add_space(8.0);
    table(ui, host);
    let empty: [InstrumentId; 0] = [];
    if let Some(output) = picker.show(
        ui.ctx(),
        &PickerEnv {
            on_tab: &empty,
            quote: None,
            replacing: None,
            overlaid: &empty,
            can_overlay: false,
            cards_on_tab: &[],
            in_list: &empty,
        },
    ) {
        match output {
            PickerOutput::Add(result) => {
                match host.add_instrument(InstrumentId::new(result.source, result.full_symbol)) {
                    Ok(()) => *notice = None,
                    Err(ConfigIssue::DuplicateInstrument(_)) => {
                        *notice = Some(tr!("Market already added").to_owned());
                    }
                    Err(_) => {
                        *notice = Some(
                        tr!("This scanner supports stock and crypto markets with candle history.")
                            .to_owned(),
                    );
                    }
                }
            }
            PickerOutput::OpenAlpacaSettings => {
                actions.push(ScannerAction::OpenAlpacaSettings);
            }
            PickerOutput::OpenOandaSettings => {
                actions.push(ScannerAction::OpenOandaSettings);
            }
            PickerOutput::OpenTiingoSettings => {
                actions.push(ScannerAction::OpenTiingoSettings);
            }
            PickerOutput::OpenBitpandaSettings | PickerOutput::OpenTwelveDataSettings => {
                *notice = Some(
                    tr!("This scanner supports stock and crypto markets with candle history.")
                        .to_owned(),
                );
            }
            PickerOutput::AddCard(_)
            | PickerOutput::Replace(_)
            | PickerOutput::Overlay(_)
            | PickerOutput::Watchlist(_)
            | PickerOutput::WatchlistCard(_) => {
                *notice = Some(
                    tr!("This scanner supports stock and crypto markets with candle history.")
                        .to_owned(),
                );
            }
        }
    }
    actions
}

fn timeframe_picker(ui: &mut Ui, host: &mut ScannerHost) {
    let timeframes = Timeframe::PRESETS;
    let labels: Vec<String> = timeframes
        .iter()
        .map(|timeframe| timeframe.label())
        .collect();
    let selected = timeframes
        .iter()
        .position(|timeframe| *timeframe == host.config().timeframe)
        .unwrap_or(0);
    if let Some(picked) = kit::menu_picker_fitted(ui, 82.0, &labels, selected, true)
        && let Some(timeframe) = timeframes.get(picked)
    {
        host.set_timeframe(*timeframe);
    }
}

fn source_controls(ui: &mut Ui, host: &mut ScannerHost) {
    let Some(scripts) = host.scripts() else {
        kit::loading::LoadingIndicator::new().size(14.0).paint_at(
            ui,
            egui::Rect::from_min_size(ui.cursor().min, vec2(14.0, 14.0)),
        );
        ui.label(tr!("Loading"));
        return;
    };
    if scripts.is_empty() {
        let message = host.scripts_error().map(str::to_owned).unwrap_or_else(|| {
            tr!("No saved scripts yet. Open Pine Studio to write one.").to_owned()
        });
        ui.label(kit::text(
            &message,
            kit::size::BODY,
            kit::REGULAR,
            ui_theme::text_secondary(),
        ));
        return;
    }

    let script_id_id = Id::unique(("pine-scanner-script-id", host.id()));
    let mut selected_script_id = ui
        .ctx()
        .data(|data| data.get_temp::<String>(script_id_id))
        .unwrap_or_default();
    let script_index = scripts
        .iter()
        .position(|entry| entry.script.id == selected_script_id)
        .unwrap_or(0);
    if !scripts
        .iter()
        .any(|entry| entry.script.id == selected_script_id)
        && let Some(entry) = scripts.get(script_index)
    {
        selected_script_id = entry.script.id.clone();
    }
    let script_labels: Vec<String> = scripts
        .iter()
        .map(|entry| entry.script.name.clone())
        .collect();
    ui.horizontal(|ui| {
        ui.label(tr!("Script"));
        if let Some(picked) = kit::menu_picker_fitted(ui, 110.0, &script_labels, script_index, true)
            && let Some(script) = scripts.get(picked)
        {
            selected_script_id = script.script.id.clone();
        }
    });
    ui.ctx()
        .data_mut(|data| data.insert_temp(script_id_id, selected_script_id.clone()));
    let Some(script) = scripts
        .iter()
        .find(|entry| entry.script.id == selected_script_id)
        .cloned()
    else {
        return;
    };
    if let Some(error) = &script.error {
        ui.label(
            kit::text(
                &error.message,
                kit::size::CAPTION,
                kit::REGULAR,
                kit::ORANGE,
            )
            .strong(),
        );
        return;
    }
    if script.sources.is_empty() {
        ui.label(tr!(
            "This script has no selectable plots, signals, or alerts."
        ));
        return;
    }

    let source_id = Id::unique(("pine-scanner-source-site", host.id()));
    let stored_site = ui
        .ctx()
        .data(|data| data.get_temp::<usize>(source_id))
        .unwrap_or(script.sources[0].site);
    let mut selected_site = if script
        .sources
        .iter()
        .any(|source| source.site == stored_site)
    {
        stored_site
    } else {
        script.sources[0].site
    };
    let source_labels = source_labels(&script.sources);
    let source_index = script
        .sources
        .iter()
        .position(|source| source.site == selected_site)
        .unwrap_or(0);
    let profile_id = Id::unique(("pine-scanner-profile-id", host.id()));
    let stored_profile = ui
        .ctx()
        .data(|data| data.get_temp::<u64>(profile_id))
        .map(ProfileId);
    let profiles: Vec<_> = host
        .config()
        .profiles
        .iter()
        .filter(|profile| profile.script_id == script.script.id)
        .cloned()
        .collect();
    let profile_index = stored_profile
        .and_then(|id| profiles.iter().position(|profile| profile.id == id))
        .unwrap_or(0);
    let mut selected_profile = profiles.get(profile_index).map(|profile| profile.id);
    let profile_labels: Vec<String> = profiles
        .iter()
        .map(|profile| format!("{} · {}", profile.name, profile.id.0))
        .collect();

    ui.horizontal(|ui| {
        ui.label(tr!("Output"));
        if let Some(picked) = kit::menu_picker_fitted(ui, 130.0, &source_labels, source_index, true)
            && let Some(source) = script.sources.get(picked)
        {
            selected_site = source.site;
        }
        ui.label(tr!("Input profile"));
        if !profile_labels.is_empty()
            && let Some(picked) =
                kit::menu_picker_fitted(ui, 120.0, &profile_labels, profile_index, true)
            && let Some(profile) = profiles.get(picked)
        {
            selected_profile = Some(profile.id);
        }
        if kit::push_button(ui, Some(Icon::Plus), tr!("Add"), true).clicked()
            && let Some(profile) = host.add_profile(&script.script.id, script.script.name.clone())
        {
            selected_profile = Some(profile);
        }
        if kit::push_button(ui, Some(Icon::Plus), tr!("Add column"), true).clicked()
            && let Some(source) = script
                .sources
                .iter()
                .find(|source| source.site == selected_site)
        {
            let profile = selected_profile
                .or_else(|| host.add_profile(&script.script.id, script.script.name.clone()));
            if let Some(profile) = profile {
                let _ = host.add_column(profile, source);
                selected_profile = Some(profile);
            }
        }
    });
    ui.ctx().data_mut(|data| {
        data.insert_temp(source_id, selected_site);
        data.insert_temp(
            profile_id,
            selected_profile.map(|id| id.0).unwrap_or_default(),
        );
    });
}

fn source_labels(sources: &[PineSource]) -> Vec<String> {
    sources
        .iter()
        .map(|source| {
            let base = source
                .title
                .as_deref()
                .filter(|title| !title.is_empty())
                .unwrap_or(&source.fingerprint);
            if sources
                .iter()
                .filter(|other| other.title == source.title)
                .count()
                > 1
            {
                format!("{base} · {}", source.site)
            } else {
                base.to_owned()
            }
        })
        .collect()
}

fn input_profiles(ui: &mut Ui, host: &mut ScannerHost) {
    let profiles = host.config().profiles.clone();
    let scripts = host.scripts().unwrap_or(&[]).to_vec();
    for profile in profiles {
        let Some(script) = scripts
            .iter()
            .find(|script| script.script.id == profile.script_id)
        else {
            continue;
        };
        let Some(schema) = &script.schema else {
            continue;
        };
        let script_changed = profile.source_hash != script.source_hash;
        if script_changed {
            ui.label(kit::text(
                tr!("The script changed. Add a new input profile to use its current outputs."),
                kit::size::CAPTION,
                kit::REGULAR,
                kit::ORANGE,
            ));
        }
        ui.horizontal(|ui| {
            let name_id = Id::unique(("pine-scanner-profile-name", host.id(), profile.id.0));
            let mut name = profile.name.clone();
            let response = kit::plain_field(
                ui,
                name_id,
                &mut name,
                tr!("Input profile"),
                kit::size::BODY,
                kit::REGULAR,
                170.0,
            );
            if response.changed()
                && let Some(stored) = host
                    .config_mut()
                    .profiles
                    .iter_mut()
                    .find(|stored| stored.id == profile.id)
            {
                stored.name = name;
            }
            if kit::push_button(ui, Some(Icon::CopyDoc), tr!("Duplicate"), true).clicked() {
                let _ = host.duplicate_profile(profile.id);
            }
            if kit::push_button(ui, Some(Icon::Trash), tr!("Remove"), true).clicked() {
                let has_columns = host
                    .config()
                    .columns
                    .iter()
                    .any(|column| column.profile_id == profile.id);
                if has_columns {
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            Id::unique(("pine-scanner-remove-profile", host.id())),
                            Some(profile.id.0),
                        )
                    });
                } else {
                    host.remove_profile(profile.id);
                }
            }
        });
        let remove_id = Id::unique(("pine-scanner-remove-profile", host.id()));
        let pending_remove = ui
            .ctx()
            .data(|data| data.get_temp::<Option<u64>>(remove_id).flatten());
        if pending_remove == Some(profile.id.0) {
            let title = tr!("Remove this input profile?");
            let result = kit::confirm(
                ui.ctx(),
                remove_id.with(profile.id.0),
                &kit::Confirm {
                    icon: Icon::Trash,
                    title: &title,
                    message: tr!("Columns that use this profile will also be removed."),
                    destructive: tr!("Remove"),
                },
            );
            if result == Some(kit::ConfirmOutcome::Confirmed) {
                host.remove_profile(profile.id);
                ui.ctx()
                    .data_mut(|data| data.insert_temp(remove_id, None::<u64>));
            } else if result.is_some() {
                ui.ctx()
                    .data_mut(|data| data.insert_temp(remove_id, None::<u64>));
            }
        }
        if script_changed {
            continue;
        }
        egui::CollapsingHeader::new(profile.name.clone())
            .id_salt(("pine-scanner-inputs", host.id(), profile.id.0))
            .default_open(false)
            .show(ui, |ui| {
                let mut values: InputValues = profile
                    .inputs
                    .iter()
                    .map(|(id, stored)| (id.clone(), InputValue::from(stored.clone())))
                    .collect();
                let before = values.clone();
                let edits =
                    crate::pine_studio::inputs::cards(ui, schema, &values, false, |input| {
                        !input.confirm
                    });
                if schema.inputs.iter().any(|input| input.confirm) {
                    ui.label(kit::text(
                        tr!("Inputs that require chart clicks are unavailable in the scanner."),
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_secondary(),
                    ));
                }
                for edit in edits {
                    apply_edit(&mut values, schema, edit);
                }
                if values != before
                    && let Some(profile) = host
                        .config_mut()
                        .profiles
                        .iter_mut()
                        .find(|candidate| candidate.id == profile.id)
                {
                    profile.inputs = values
                        .iter()
                        .map(|(id, value)| (id.clone(), StoredInput::from(value)))
                        .collect();
                }
            });
    }
}

fn table(ui: &mut Ui, host: &mut ScannerHost) {
    let config = host.config().clone();
    let table_id = Id::unique(("pine-scanner-table", host.id()));
    if config.instruments.is_empty() {
        ui.add_space(18.0);
        ui.label(tr!("No markets found"));
        return;
    }
    let total_width = INSTRUMENT_WIDTH + COLUMN_WIDTH * config.columns.len() as f32;
    egui::ScrollArea::both()
        .id_salt(table_id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_min_width(total_width.max(INSTRUMENT_WIDTH));
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(INSTRUMENT_WIDTH, 54.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.label(kit::text(
                            tr!("Market"),
                            kit::size::BODY,
                            kit::SEMIBOLD,
                            ui_theme::text_primary(),
                        ));
                    },
                );
                for (index, column) in config.columns.iter().enumerate() {
                    let name = script_name(host, column);
                    column_header(ui, host, column, index, name);
                }
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt(table_id.with("rows"))
                .max_height(ui.available_height())
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for instrument in &config.instruments {
                        let mut remove_instrument = false;
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                vec2(INSTRUMENT_WIDTH, ROW_HEIGHT),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(kit::text(
                                            instrument.source.display_symbol(&instrument.symbol),
                                            kit::size::BODY,
                                            kit::MEDIUM,
                                            ui_theme::text_primary(),
                                        ));
                                        remove_instrument = kit::push_button(
                                            ui,
                                            Some(Icon::Xmark),
                                            tr!("Remove"),
                                            true,
                                        )
                                        .clicked();
                                    });
                                    ui.label(kit::text(
                                        instrument.source.display_name(),
                                        kit::size::CAPTION,
                                        kit::REGULAR,
                                        ui_theme::text_secondary(),
                                    ));
                                    let mode = match host.data_mode(instrument) {
                                        "streaming" => tr!("Live"),
                                        "polling" => tr!("Polling"),
                                        _ => tr!("Stale"),
                                    };
                                    ui.label(kit::text(
                                        mode,
                                        kit::size::CAPTION,
                                        kit::REGULAR,
                                        ui_theme::text_tertiary(),
                                    ));
                                    if let Some(updated) = host.last_update_ms(instrument) {
                                        ui.label(kit::text(
                                            crate::format::timestamp(updated),
                                            kit::size::CAPTION,
                                            kit::REGULAR,
                                            ui_theme::text_secondary(),
                                        ));
                                    }
                                },
                            );
                            for column in &config.columns {
                                ui.allocate_ui_with_layout(
                                    vec2(COLUMN_WIDTH, ROW_HEIGHT),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        show_cell(
                                            ui,
                                            host.cell(instrument, column, crate::clock::now_ms()),
                                        )
                                    },
                                );
                            }
                        });
                        if remove_instrument {
                            host.remove_instrument(instrument);
                        }
                        ui.separator();
                    }
                });
        });
}

fn column_header(
    ui: &mut Ui,
    host: &mut ScannerHost,
    column: &Column,
    index: usize,
    profile_name: String,
) {
    let column = column.clone();
    ui.allocate_ui_with_layout(
        vec2(COLUMN_WIDTH, 54.0),
        Layout::top_down(Align::Min),
        |ui| {
            let source_title = host
                .scripts()
                .and_then(|scripts| {
                    let profile = host
                        .config()
                        .profiles
                        .iter()
                        .find(|profile| profile.id == column.profile_id)?;
                    let script = scripts
                        .iter()
                        .find(|script| script.script.id == profile.script_id)?;
                    if script.source_hash != profile.source_hash {
                        return None;
                    }
                    script
                        .sources
                        .iter()
                        .find(|source| {
                            source.site == column.source.site
                                && source.fingerprint == column.source.fingerprint
                        })
                        .and_then(|source| source.title.clone())
                })
                .unwrap_or_else(|| column.source.fingerprint.clone());
            let label_id = Id::unique(("pine-scanner-column-label", host.id(), column.id.0));
            let mut label = column.label.clone().unwrap_or(source_title.clone());
            let response = kit::plain_field(
                ui,
                label_id,
                &mut label,
                &source_title,
                kit::size::BODY,
                kit::MEDIUM,
                COLUMN_WIDTH - 8.0,
            );
            if response.changed()
                && let Some(stored) = host
                    .config_mut()
                    .columns
                    .iter_mut()
                    .find(|stored| stored.id == column.id)
            {
                stored.label = (!label.trim().is_empty() && label != source_title).then_some(label);
            }
            let mut action = None;
            ui.horizontal(|ui| {
                ui.label(kit::text(
                    profile_name,
                    kit::size::CAPTION,
                    kit::REGULAR,
                    ui_theme::text_secondary(),
                ));
                if kit::push_button(ui, Some(Icon::ChevronLeft), tr!("Move Left"), index > 0)
                    .clicked()
                {
                    action = Some(-1);
                }
                if kit::push_button(
                    ui,
                    Some(Icon::ChevronRight),
                    tr!("Move Right"),
                    index + 1 < host.config().columns.len(),
                )
                .clicked()
                {
                    action = Some(1);
                }
                if kit::push_button(ui, Some(Icon::Xmark), tr!("Remove"), true).clicked() {
                    action = Some(isize::MIN);
                }
            });
            if let Some(direction) = action {
                if direction == isize::MIN {
                    host.remove_column(column.id);
                } else {
                    host.move_column(column.id, direction);
                }
            }
        },
    );
}

fn script_name(host: &ScannerHost, column: &Column) -> String {
    host.config()
        .profiles
        .iter()
        .find(|profile| profile.id == column.profile_id)
        .map_or_else(
            || tr!("Input profile").to_owned(),
            |profile| profile.name.clone(),
        )
}

fn show_cell(ui: &mut Ui, cell: ScannerCell<'_>) {
    match cell {
        ScannerCell::Loading => {
            ui.add(kit::loading::LoadingIndicator::new().size(14.0));
        }
        ScannerCell::ProviderError(error) => {
            ui.label(kit::text("!", kit::size::BODY, kit::BOLD, kit::ORANGE))
                .on_hover_text(crate::service::provider_message::message(error));
        }
        ScannerCell::ScriptError(error) => {
            ui.label(kit::text("!", kit::size::BODY, kit::BOLD, kit::ORANGE))
                .on_hover_text(error.message.clone());
        }
        ScannerCell::MissingScript => {
            ui.label(kit::text("!", kit::size::BODY, kit::BOLD, kit::ORANGE))
                .on_hover_text(tr!("This script is no longer in the library."));
        }
        ScannerCell::MissingSource => {
            ui.label(kit::text("!", kit::size::BODY, kit::BOLD, kit::ORANGE))
                .on_hover_text(tr!("This source is no longer available."));
        }
        ScannerCell::Plot {
            value,
            time,
            provisional,
        } => {
            let text = value.map_or_else(
                || "na".to_owned(),
                |value| crate::model::chart::price_format::PriceFormat::default().format(value),
            );
            let label = if provisional {
                format!("~{text}")
            } else {
                text
            };
            ui.vertical(|ui| {
                ui.label(kit::text(
                    label,
                    kit::size::BODY,
                    kit::REGULAR,
                    ui_theme::text_primary(),
                ));
                if let Some(time) = time {
                    ui.label(kit::text(
                        crate::format::timestamp(time),
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_secondary(),
                    ));
                }
            });
        }
        ScannerCell::Marker {
            present,
            text,
            character,
            time,
        } => {
            let label = if present {
                text.or(character).unwrap_or("●")
            } else {
                "—"
            };
            ui.vertical(|ui| {
                ui.label(kit::text(
                    label,
                    kit::size::BODY,
                    kit::MEDIUM,
                    if present {
                        ui_theme::up()
                    } else {
                        ui_theme::text_secondary()
                    },
                ))
                .on_hover_text(if present {
                    time.map_or_else(String::new, crate::format::timestamp)
                } else {
                    tr!("No signal").to_owned()
                });
                if let Some(time) = time {
                    ui.label(kit::text(
                        crate::format::timestamp(time),
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_secondary(),
                    ));
                }
            });
        }
        ScannerCell::Arrow { direction, time } => {
            let (glyph, color) = match direction {
                Some(ArrowDirection::Up) => ("↑", ui_theme::up()),
                Some(ArrowDirection::Down) => ("↓", ui_theme::down()),
                None => ("—", ui_theme::text_secondary()),
            };
            ui.vertical(|ui| {
                ui.label(kit::text(glyph, kit::size::BODY, kit::MEDIUM, color))
                    .on_hover_text(if direction.is_none() {
                        tr!("No signal").to_owned()
                    } else {
                        time.map_or_else(String::new, crate::format::timestamp)
                    });
                if let Some(time) = time {
                    ui.label(kit::text(
                        crate::format::timestamp(time),
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_secondary(),
                    ));
                }
            });
        }
        ScannerCell::Alert { event } => {
            if let Some(event) = event {
                ui.vertical(|ui| {
                    ui.label(kit::text(
                        &event.message,
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_primary(),
                    ));
                    ui.label(kit::text(
                        crate::format::timestamp(event.time),
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_secondary(),
                    ));
                    ui.label(kit::text(
                        if event.is_confirmed {
                            tr!("Confirmed")
                        } else {
                            tr!("Provisional")
                        },
                        kit::size::CAPTION,
                        kit::REGULAR,
                        ui_theme::text_secondary(),
                    ));
                });
            } else {
                ui.label(kit::text(
                    "—",
                    kit::size::BODY,
                    kit::REGULAR,
                    ui_theme::text_secondary(),
                ))
                .on_hover_text(tr!("No alert fired in evaluated history"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::pine::scanner::SourceKind;
    use crate::model::pine::scanner::{
        ColumnId, InputProfile, ProfileId, ScannerConfig, SourceReference,
    };
    use crate::store::{SharedStore, Store};
    use crate::ui::chart::symbol_picker::SymbolPicker;
    use crate::ui::render_tests::{Screen, gallery_dir};
    use crate::ui::theme::{self, AppTheme};
    use degenview_market_core::DataSource;
    use std::sync::Mutex;

    #[test]
    #[ignore = "writes scanner screenshots for manual inspection"]
    fn gallery_of_pine_scanner() {
        let Some(_) = gallery_dir() else {
            return;
        };
        let store: SharedStore = SharedStore::new(Mutex::new(
            Store::open_in_memory().expect("in-memory store"),
        ));
        let config = ScannerConfig {
            instruments: vec![
                InstrumentId::new(DataSource::Binance, "BTCUSDT"),
                InstrumentId::new(DataSource::Alpaca, "AAPL"),
            ],
            profiles: vec![InputProfile {
                id: ProfileId(1),
                script_id: "gallery-script".into(),
                script_name: "Example".into(),
                source_revision: Some("revision".into()),
                source_hash: "source".into(),
                name: "Default".into(),
                inputs: std::collections::HashMap::new(),
            }],
            columns: vec![
                Column {
                    id: ColumnId(2),
                    profile_id: ProfileId(1),
                    source: SourceReference {
                        kind: SourceKind::Plot,
                        site: 2,
                        fingerprint: "plot(close)".into(),
                    },
                    label: Some("Close".into()),
                },
                Column {
                    id: ColumnId(3),
                    profile_id: ProfileId(1),
                    source: SourceReference {
                        kind: SourceKind::AlertCondition,
                        site: 4,
                        fingerprint: "alertcondition(close > open, \"Up\")".into(),
                    },
                    label: Some("Up signal".into()),
                },
            ],
            next_id: 4,
            ..ScannerConfig::default()
        };

        for (name, appearance, width) in [
            ("dark", AppTheme::Dark, 1100.0),
            ("light-narrow", AppTheme::Light, 960.0),
        ] {
            let mut screen = Screen::new(vec2(width, 660.0));
            theme::apply(&screen.ctx, appearance);
            let mut host = ScannerHost::new(1, config.clone());
            let mut picker = SymbolPicker::new(store.clone());
            let mut notice = None;
            let mut last = None;
            for _ in 0..4 {
                theme::sync(&screen.ctx);
                last = Some(screen.run(Vec::new(), |ui| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(ui_theme::background()))
                        .show(ui, |ui| show(ui, &mut host, &mut picker, &mut notice));
                }));
            }
            screen.save(&format!("pine-scanner-{name}"), last.expect("a frame"));
        }
    }
}
