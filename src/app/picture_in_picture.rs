use super::DegenViewApp;
use crate::app::tabs::TabContent;
use degenview_market_core::lock::lock;
use eframe::egui;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PictureInPictureTarget {
    pub(super) tab_id: u64,
    pub(super) chart_id: u64,
    pub(super) chart_generation: u64,
    generation: u64,
}

#[derive(Default)]
pub(super) struct PictureInPictureState {
    target: Option<PictureInPictureTarget>,
    generation: u64,
    focus_requested: bool,
    minimized: bool,
}

impl PictureInPictureState {
    pub(super) fn open(
        &mut self,
        tab_id: u64,
        chart_id: u64,
        chart_generation: u64,
    ) -> PictureInPictureTarget {
        if let Some(target) = self.target.filter(|target| {
            target.tab_id == tab_id
                && target.chart_id == chart_id
                && target.chart_generation == chart_generation
        }) {
            self.focus_requested = true;
            self.minimized = false;
            return target;
        }

        self.generation = self.generation.wrapping_add(1).max(1);
        let target = PictureInPictureTarget {
            tab_id,
            chart_id,
            chart_generation,
            generation: self.generation,
        };
        self.target = Some(target);
        self.focus_requested = true;
        self.minimized = false;
        target
    }

    pub(super) fn target(&self) -> Option<PictureInPictureTarget> {
        self.target
    }

    pub(super) fn is_current(&self, target: PictureInPictureTarget) -> bool {
        self.target == Some(target)
    }

    pub(super) fn active_tab(&self) -> Option<u64> {
        if self.minimized {
            None
        } else {
            self.target.map(|target| target.tab_id)
        }
    }

    pub(super) fn take_focus(&mut self, target: PictureInPictureTarget) -> bool {
        if self.target != Some(target) || !self.focus_requested {
            return false;
        }
        self.focus_requested = false;
        true
    }

    pub(super) fn set_minimized(&mut self, target: PictureInPictureTarget, minimized: bool) {
        if self.target == Some(target) {
            self.minimized = minimized;
        }
    }

    pub(super) fn is_minimized(&self, target: PictureInPictureTarget) -> bool {
        self.target == Some(target) && self.minimized
    }

    pub(super) fn close_if(&mut self, target: PictureInPictureTarget) -> bool {
        if self.target != Some(target) {
            return false;
        }
        self.target = None;
        self.focus_requested = false;
        self.minimized = false;
        true
    }
}

impl DegenViewApp {
    pub(super) fn open_picture_in_picture(
        &self,
        ctx: &egui::Context,
        tab_id: u64,
        chart_id: u64,
        chart_generation: u64,
    ) {
        let Some(content) = self.tabs.shared().content(tab_id) else {
            return;
        };
        let valid = {
            let content = lock(&content);
            match &*content {
                TabContent::Chart(workspace) => workspace
                    .picture_in_picture_title(chart_id, chart_generation)
                    .is_some(),
                _ => false,
            }
        };
        if !valid {
            return;
        }

        lock(&self.picture_in_picture).open(tab_id, chart_id, chart_generation);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        #[cfg(target_os = "windows")]
        {
            let viewport = super::window::picture_in_picture_viewport_id();
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            ctx.request_repaint_of(viewport);
        }
    }
}

pub(super) fn shared_state() -> Arc<Mutex<PictureInPictureState>> {
    Arc::new(Mutex::new(PictureInPictureState::default()))
}

pub(super) fn close_window(
    ctx: &egui::Context,
    state: &Arc<Mutex<PictureInPictureState>>,
    target: PictureInPictureTarget,
) {
    if lock(state).close_if(target) {
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_in_picture_reopening_the_same_chart_reuses_its_binding_and_requests_focus() {
        let mut state = PictureInPictureState::default();
        let first = state.open(3, 7, 11);
        assert!(state.take_focus(first));

        let reopened = state.open(3, 7, 11);
        assert_eq!(reopened, first);
        assert!(state.take_focus(reopened));
    }

    #[test]
    fn picture_in_picture_retargeting_makes_old_window_callbacks_harmless() {
        let mut state = PictureInPictureState::default();
        let old = state.open(3, 7, 11);
        let current = state.open(3, 7, 12);

        assert_ne!(old, current);
        assert!(!state.close_if(old));
        assert_eq!(state.target(), Some(current));

        let retargeted = state.open(4, 9, 13);
        assert_ne!(current, retargeted);
        assert!(!state.close_if(current));
        assert_eq!(state.target(), Some(retargeted));
    }

    #[test]
    fn picture_in_picture_minimizing_releases_only_its_activity_demand() {
        let mut state = PictureInPictureState::default();
        let target = state.open(3, 7, 11);
        assert_eq!(state.active_tab(), Some(3));

        state.set_minimized(target, true);
        assert_eq!(state.active_tab(), None);
        assert!(state.is_minimized(target));

        state.set_minimized(target, false);
        assert_eq!(state.active_tab(), Some(3));
    }
}
