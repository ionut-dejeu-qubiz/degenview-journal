//! The Paper accounts side panel: choose an account, edit its name and leverage, or delete it.

use crate::i18n::tr;
use crate::model::paper::PaperAccount;
use crate::ui::icons::Icon;
use crate::ui::{kit, theme};
use eframe::egui;

#[derive(Default)]
pub struct State {
    account_id: Option<u64>,
    name: String,
    leverage: String,
    pending_delete: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Select(u64),
    Update {
        account_id: u64,
        name: String,
        leverage: f64,
    },
    Delete(u64),
}

fn field_error(state: &State) -> Option<&'static str> {
    if state.name.trim().is_empty() {
        return Some(tr!("Enter a name."));
    }
    match state.leverage.trim().parse::<f64>() {
        Err(_) => Some(tr!("Enter a number.")),
        Ok(value) if !value.is_finite() || !(1.0..=1000.0).contains(&value) => {
            Some(tr!("Must be between 1× and 1000×."))
        }
        Ok(_) => None,
    }
}

pub fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    accounts: &[PaperAccount],
    selected: Option<u64>,
) -> Vec<Action> {
    let mut actions = Vec::new();
    ui.vertical(|ui| {
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.heading(tr!("Paper Accounts"));
        });
        ui.add_space(12.0);
        egui::ScrollArea::vertical()
            .id_salt("paper-account-manager-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.scope(|ui| {
                    ui.set_max_width(ui.available_width() - 32.0);
                    ui.add_space(4.0);
                    for account in accounts {
                        let is_selected = selected == Some(account.id);
                        let response = ui.selectable_label(is_selected, &account.name);
                        if response.clicked() && !is_selected {
                            actions.push(Action::Select(account.id));
                        }
                    }
                    ui.add_space(14.0);
                    if let Some(account) =
                        selected.and_then(|id| accounts.iter().find(|account| account.id == id))
                    {
                        if state.account_id != Some(account.id) {
                            state.account_id = Some(account.id);
                            state.name.clone_from(&account.name);
                            state.leverage = format!("{}", account.settings.leverage.stocks);
                            state.error = None;
                        }
                        section(ui, tr!("Paper trading settings"));
                        kit::field(
                            ui,
                            ("paper-account-name", account.id),
                            tr!("Name"),
                            None,
                            tr!("Account name"),
                            &mut state.name,
                            false,
                        );
                        ui.add_space(8.0);
                        kit::field(
                            ui,
                            ("paper-account-leverage", account.id),
                            tr!("Leverage"),
                            Some(tr!("Applies to every market.")),
                            "1",
                            &mut state.leverage,
                            false,
                        );
                        ui.add_space(12.0);
                        let leverage = state.leverage.trim().parse::<f64>().ok();
                        let valid = field_error(state).is_none();
                        if let Some(error) = field_error(state) {
                            ui.label(egui::RichText::new(error).color(theme::text_secondary()));
                            ui.add_space(8.0);
                        }
                        if kit::push_button(ui, None, tr!("Save Changes"), valid).clicked()
                            && let Some(leverage) = leverage
                        {
                            actions.push(Action::Update {
                                account_id: account.id,
                                name: state.name.trim().to_owned(),
                                leverage,
                            });
                        }
                        ui.add_space(16.0);
                        let can_delete = accounts.len() > 1;
                        if kit::push_button(
                            ui,
                            Some(Icon::Trash),
                            tr!("Delete Account…"),
                            can_delete,
                        )
                        .clicked()
                        {
                            state.pending_delete = Some(account.id);
                        }
                    } else {
                        ui.label(tr!("No account"));
                    }
                    if let Some(error) = &state.error {
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(error).color(kit::RED));
                    }
                });
            });
    });

    if let Some(id) = state.pending_delete
        && let Some(account) = accounts.iter().find(|account| account.id == id)
    {
        match crate::ui::paper::header::delete_confirm(ui.ctx(), &account.name) {
            Some(kit::ConfirmOutcome::Confirmed) => {
                state.pending_delete = None;
                actions.push(Action::Delete(id));
            }
            Some(kit::ConfirmOutcome::Cancelled) => state.pending_delete = None,
            None => {}
        }
    }
    actions
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add(egui::Label::new(kit::text(
        title,
        kit::size::HEADLINE,
        kit::BOLD,
        theme::text_primary(),
    )));
    ui.add_space(8.0);
}
