//! Connects suggestion commits to the live tab and its current execution context.

use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use eframe::egui;

use super::DegenViewApp;
use super::tabs::TabContent;
use crate::host::tab::window::{TabWindowHost, VisibleTabError};
use crate::host::trade_suggestion::{CommitPermit, CommitPurpose, MonitorError};
use crate::service::chart_series::ChartFence;
use crate::store::scripts::registry::{LibraryRegistry, RevisionError};
use crate::workspace::trade_suggestions::CommitContext;

struct WorkspacePermit {
    tab_id: u64,
    tab: Weak<Mutex<TabContent>>,
    windows: TabWindowHost,
    context: CommitContext,
    chart_fence: ChartFence,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl CommitPermit for WorkspacePermit {
    fn with_permit(
        &self,
        purpose: CommitPurpose,
        transaction: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError>,
    ) -> Result<(), MonitorError> {
        let tab = self.tab.upgrade();
        let mut visible = None;
        let mut content = None;
        let mut library = None;
        let mut chart_fence = None;
        let mut acquire = || {
            visible = Some(self.windows.try_hold_visible(self.tab_id).map_err(
                |error| match error {
                    VisibleTabError::Busy => MonitorError::WorkspaceBusy,
                    VisibleTabError::Hidden => MonitorError::Obsolete,
                },
            )?);
            let tab = tab.as_ref().ok_or(MonitorError::Obsolete)?;
            let guard = match tab.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(MonitorError::WorkspaceBusy);
                }
                // A poisoned workspace cannot prove that its state is still sound.
                Err(std::sync::TryLockError::Poisoned(_)) => return Err(MonitorError::Obsolete),
            };
            let TabContent::Chart(workspace) = &*guard else {
                return Err(MonitorError::Obsolete);
            };
            if !workspace.suggestion_context_is_current(&self.context) {
                return Err(MonitorError::Obsolete);
            }
            library = Some(
                LibraryRegistry::try_hold_revision(self.context.library_revision()).map_err(
                    |error| match error {
                        RevisionError::Busy => MonitorError::WorkspaceBusy,
                        RevisionError::Changed => MonitorError::Obsolete,
                    },
                )?,
            );
            if let CommitPurpose::Paper(ref ticket) = purpose {
                if !workspace.suggestion_ticket_matches(ticket) {
                    return Err(MonitorError::Obsolete);
                }
            }
            if matches!(purpose, CommitPurpose::Acceptance | CommitPurpose::Paper(_)) {
                let fence = self
                    .chart_fence
                    .try_hold()
                    .ok_or(MonitorError::WorkspaceBusy)?;
                let snapshot = fence
                    .chart(Instant::now())
                    .map_err(|()| MonitorError::WorkspaceBusy)?;
                if !workspace.suggestion_acceptance_feed_current(
                    &self.context,
                    snapshot.as_ref(),
                    (self.clock)(),
                ) {
                    return Err(MonitorError::Obsolete);
                }
                chart_fence = Some(fence);
            }
            content = Some(guard);
            Ok(())
        };
        let result = transaction(&mut acquire);
        drop(acquire);
        drop(chart_fence);
        drop(library);
        drop(content);
        drop(visible);
        result
    }
}

impl DegenViewApp {
    /// Drives only session-confirmed runs; their worker checks the same tab again at commit.
    pub(super) fn tick_trade_suggestions(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let now_ms = crate::clock::now_ms();
        let generation = self.session.generation();
        let mut needs_save = false;
        for slot in self.tabs.slots() {
            let tab_id = slot.id();
            let windows = self.tabs.windows().clone();
            let visible = windows.is_tab_visible(tab_id);
            let weak = Arc::downgrade(&slot.content);
            if let Ok(mut content) = slot.content.lock()
                && let TabContent::Chart(workspace) = &mut *content
            {
                needs_save |= workspace.tick_suggestions(
                    now,
                    now_ms,
                    visible,
                    generation,
                    |snapshot, chart, script| {
                        self.session.suggestion_state_saved(snapshot, chart, script)
                    },
                    |context| {
                        let chart_fence = ChartFence::new(context.market(), context.timeframe());
                        Arc::new(WorkspacePermit {
                            tab_id,
                            tab: weak.clone(),
                            windows: windows.clone(),
                            context,
                            chart_fence,
                            clock: Arc::new(crate::clock::now_ms),
                        })
                    },
                    Some(ctx.into()),
                );
            }
        }
        if needs_save {
            self.session.request_save();
        }
    }
}

#[cfg(test)]
mod tests;
