//! State transitions for a trade suggestion's entry window and user decision.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Identifies one execution revision on a particular market and session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunKey {
    pub instance_id: String,
    pub revision: String,
    pub listing: String,
    pub timeframe: String,
    pub session: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SignalKey {
    pub run: RunKey,
    pub rule_id: String,
    pub close_ms: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum EntryType {
    Limit,
    Market,
}

/// Signal terms are immutable, even when the script or its inputs later change.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SignalTerms {
    pub script_name: String,
    pub side: Side,
    pub entry_type: EntryType,
    pub prices: Prices,
    pub quote_currency: String,
    pub ttl_minutes: u32,
    pub max_bars: u32,
    pub reason: String,
    pub inputs: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PaperLink {
    pub account_id: u64,
    pub parent_order_id: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Suggestion {
    pub key: SignalKey,
    pub terms: SignalTerms,
    pub observed_ms: i64,
    pub window: EntryWindow,
    pub paper_link: Option<PaperLink>,
}

/// Persisted separately from history, so pagination cannot lose the live baseline.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunCursor {
    pub close_ms: i64,
    pub rules: BTreeMap<String, RuleMonitor>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Side {
    Long,
    Short,
}

/// Prices are frozen at the signal candle and expressed in the market's quote currency.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Prices {
    pub entry: f64,
    pub stop_loss: f64,
    pub take_profit: f64,
}

impl Prices {
    pub fn valid_for(self, side: Side) -> bool {
        if !self.entry.is_finite()
            || !self.stop_loss.is_finite()
            || !self.take_profit.is_finite()
            || self.entry <= 0.0
            || self.stop_loss <= 0.0
            || self.take_profit <= 0.0
        {
            return false;
        }
        match side {
            Side::Long => self.stop_loss < self.entry && self.entry < self.take_profit,
            Side::Short => self.take_profit < self.entry && self.entry < self.stop_loss,
        }
    }
}

/// Tracks one rule's trigger over confirmed candles, including its historical warm-up.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TriggerState {
    previous: Option<bool>,
    last_bar_ms: Option<i64>,
}

impl TriggerState {
    /// Returns true for a new eligible edge. A missing value requires a fresh baseline.
    pub fn observe(&mut self, close_ms: i64, trigger: Option<bool>, eligible: bool) -> bool {
        if self.last_bar_ms.is_some_and(|last| close_ms <= last) {
            return false;
        }
        self.last_bar_ms = Some(close_ms);
        let edge = self.previous == Some(false) && trigger == Some(true) && eligible;
        self.previous = trigger;
        edge
    }

    /// A gap makes the previous trigger value unsuitable as a live baseline.
    pub fn interrupt(&mut self) {
        self.previous = None;
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Decision {
    Pending,
    Accepted { at_ms: i64 },
    Dismissed { at_ms: i64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionCommand {
    Accept,
    Dismiss,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionOutcome {
    Accepted { at_ms: i64 },
    Dismissed { at_ms: i64 },
    Expired,
    Unavailable,
    Changed,
    NotFound,
    AlreadyDecided,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ExpiryReason {
    TimeLimit,
    BarLimit,
    ConditionFailed,
    MonitoringInterrupted,
    Dismissed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Expiry {
    pub at_ms: i64,
    pub reason: ExpiryReason,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EntryWindow {
    pub decision: Decision,
    pub expiry: Option<Expiry>,
    pub deadline_ms: Option<i64>,
    pub bars_remaining: Option<u32>,
    pub last_bar_ms: i64,
}

impl EntryWindow {
    /// Builds a window from the signal candle's close and its configured limits.
    pub fn new(signal_close_ms: i64, ttl_minutes: u32, max_bars: u32) -> Option<Self> {
        if ttl_minutes == 0 && max_bars == 0 {
            return None;
        }
        let deadline_ms = if ttl_minutes == 0 {
            None
        } else {
            Some(signal_close_ms.checked_add(i64::from(ttl_minutes) * 60_000)?)
        };
        Some(Self {
            decision: Decision::Pending,
            expiry: None,
            deadline_ms,
            bars_remaining: (max_bars > 0).then_some(max_bars),
            last_bar_ms: signal_close_ms,
        })
    }

    /// Processes the wall-clock deadline independently of candle updates.
    pub fn advance_time(&mut self, now_ms: i64) {
        if self.expiry.is_none()
            && let Some(deadline) = self.deadline_ms
            && now_ms >= deadline
        {
            self.expiry = Some(Expiry {
                at_ms: deadline,
                reason: ExpiryReason::TimeLimit,
            });
        }
    }

    /// Ends monitoring when continuity cannot be established. A time limit that
    /// already elapsed takes precedence; an earlier interruption takes precedence
    /// over a timeout processed before the interruption was discovered.
    pub fn interrupt(&mut self, at_ms: i64) {
        if at_ms < self.last_bar_ms {
            return;
        }
        self.advance_time(at_ms);
        match self.expiry {
            None => {}
            Some(expiry) if expiry.reason == ExpiryReason::TimeLimit && at_ms < expiry.at_ms => {}
            Some(_) => return,
        }
        self.expiry = Some(Expiry {
            at_ms,
            reason: ExpiryReason::MonitoringInterrupted,
        });
    }

    /// Processes one subsequent confirmed candle. Duplicate or older candles have no effect.
    pub fn confirmed_bar(&mut self, close_ms: i64, valid: bool) -> bool {
        if close_ms <= self.last_bar_ms {
            return false;
        }
        // A feed may settle a candle after the wall-clock timer has fired. Its close can
        // precede the deadline, so its bar limit or condition may have ended the window first.
        let later_timeout = match self.expiry {
            Some(expiry) if expiry.reason == ExpiryReason::TimeLimit && close_ms < expiry.at_ms => {
                self.expiry.take()
            }
            Some(_) => return false,
            None => None,
        };
        self.advance_time(close_ms);
        if self.expiry.is_some() {
            return true;
        }
        self.last_bar_ms = close_ms;
        if let Some(remaining) = &mut self.bars_remaining {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                self.expiry = Some(Expiry {
                    at_ms: close_ms,
                    reason: ExpiryReason::BarLimit,
                });
                return true;
            }
        }
        if !valid {
            self.expiry = Some(Expiry {
                at_ms: close_ms,
                reason: ExpiryReason::ConditionFailed,
            });
        }
        if self.expiry.is_none() {
            self.expiry = later_timeout;
        }
        true
    }

    pub fn accept(&mut self, now_ms: i64) -> bool {
        if matches!(self.decision, Decision::Accepted { .. }) {
            return true;
        }
        if now_ms < self.last_bar_ms {
            return false;
        }
        self.advance_time(now_ms);
        if self.expiry.is_some() || self.decision != Decision::Pending {
            return false;
        }
        self.decision = Decision::Accepted { at_ms: now_ms };
        true
    }

    pub fn dismiss(&mut self, now_ms: i64) -> bool {
        if now_ms < self.last_bar_ms {
            return false;
        }
        self.advance_time(now_ms);
        if self.expiry.is_some() || self.decision != Decision::Pending {
            return false;
        }
        self.decision = Decision::Dismissed { at_ms: now_ms };
        self.expiry = Some(Expiry {
            at_ms: now_ms,
            reason: ExpiryReason::Dismissed,
        });
        true
    }
}

/// A rule's confirmed observations. Each rule has its own trigger state; the
/// caller retains the window and its history when a new one is created.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuleMonitor {
    trigger: TriggerState,
}

impl RuleMonitor {
    /// Applies a confirmed observation in candle order. Warm-up seeds the edge
    /// detector only and must not rewrite a previously persisted window.
    /// Missing values interrupt monitoring instead of treating `valid` as false.
    /// Returns true only when the caller should create a new live suggestion.
    pub fn confirmed_bar(
        &mut self,
        close_ms: i64,
        trigger: Option<bool>,
        valid: Option<bool>,
        live: bool,
        window: Option<&mut EntryWindow>,
    ) -> bool {
        if self
            .trigger
            .last_bar_ms
            .is_some_and(|last| close_ms <= last)
        {
            return false;
        }
        let unresolved = window.as_ref().is_some_and(|window| {
            window.expiry.is_none()
                || window.expiry.is_some_and(|expiry| {
                    expiry.reason == ExpiryReason::TimeLimit && close_ms < expiry.at_ms
                })
        });
        if trigger.is_none() || valid.is_none() {
            self.trigger.observe(close_ms, None, false);
            if live && let Some(window) = window {
                window.interrupt(close_ms);
            }
            return false;
        }
        let edge = self.trigger.observe(
            close_ms,
            trigger,
            live && valid == Some(true) && !unresolved,
        );
        if live && let Some(window) = window {
            window.confirmed_bar(close_ms, valid == Some(true));
        }
        edge
    }

    /// Call on a gap or suspension before establishing a new live baseline.
    pub fn interrupt(&mut self, at_ms: i64, window: Option<&mut EntryWindow>) {
        self.trigger.interrupt();
        if let Some(window) = window {
            window.interrupt(at_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_requires_a_new_edge_and_consumes_blocked_edges() {
        let mut trigger = TriggerState::default();
        assert!(!trigger.observe(1, Some(false), false));
        assert!(!trigger.observe(2, Some(true), false));
        assert!(!trigger.observe(3, Some(true), true));
        assert!(!trigger.observe(4, Some(false), true));
        assert!(trigger.observe(5, Some(true), true));
        assert!(!trigger.observe(5, Some(false), true));
        assert!(!trigger.observe(6, None, true));
        assert!(!trigger.observe(7, Some(true), true));
    }

    #[test]
    fn prices_require_finite_positive_side_ordered_levels() {
        let prices = Prices {
            entry: 100.0,
            stop_loss: 90.0,
            take_profit: 120.0,
        };
        assert!(prices.valid_for(Side::Long));
        assert!(!prices.valid_for(Side::Short));
        assert!(
            Prices {
                entry: 100.0,
                stop_loss: 110.0,
                take_profit: 80.0
            }
            .valid_for(Side::Short)
        );
        assert!(
            !Prices {
                stop_loss: f64::NAN,
                ..prices
            }
            .valid_for(Side::Long)
        );
        assert!(
            !Prices {
                stop_loss: 0.0,
                ..prices
            }
            .valid_for(Side::Long)
        );
        assert!(
            !Prices {
                stop_loss: 100.0,
                ..prices
            }
            .valid_for(Side::Long)
        );
    }

    #[test]
    fn accepted_suggestion_retains_decision_after_invalidation() {
        let mut window = EntryWindow::new(1_000, 30, 3).unwrap();
        assert!(window.accept(2_000));
        assert!(window.confirmed_bar(3_000, false));
        assert_eq!(window.decision, Decision::Accepted { at_ms: 2_000 });
        assert_eq!(window.expiry.unwrap().reason, ExpiryReason::ConditionFailed);
        assert!(window.accept(4_000));
        assert_eq!(window.decision, Decision::Accepted { at_ms: 2_000 });
    }

    #[test]
    fn time_limit_wins_at_a_candle_close() {
        let mut window = EntryWindow::new(1_000, 1, 1).unwrap();
        assert!(window.confirmed_bar(61_000, false));
        assert_eq!(window.expiry.unwrap().reason, ExpiryReason::TimeLimit);
        assert!(!window.accept(61_000));
    }

    #[test]
    fn late_settlement_records_the_earliest_expiry() {
        let mut window = EntryWindow::new(1_000, 1, 3).unwrap();
        window.advance_time(70_000);
        assert!(window.confirmed_bar(30_000, false));
        assert_eq!(
            window.expiry,
            Some(Expiry {
                at_ms: 30_000,
                reason: ExpiryReason::ConditionFailed,
            })
        );

        let mut window = EntryWindow::new(1_000, 1, 3).unwrap();
        window.advance_time(70_000);
        assert!(window.confirmed_bar(30_000, true));
        assert_eq!(
            window.expiry,
            Some(Expiry {
                at_ms: 61_000,
                reason: ExpiryReason::TimeLimit,
            })
        );
    }

    #[test]
    fn duplicate_and_out_of_order_bars_do_not_consume_the_limit() {
        let mut window = EntryWindow::new(1_000, 0, 2).unwrap();
        assert!(window.confirmed_bar(2_000, true));
        assert!(!window.confirmed_bar(2_000, false));
        // Candle settlement can arrive after the clock has advanced past its close.
        window.advance_time(3_000);
        assert!(window.confirmed_bar(2_500, false));
        assert_eq!(window.expiry.unwrap().reason, ExpiryReason::BarLimit);
    }

    #[test]
    fn duplicate_bar_does_not_consume_the_limit() {
        let mut window = EntryWindow::new(1_000, 0, 2).unwrap();
        assert!(window.confirmed_bar(2_000, true));
        assert!(!window.confirmed_bar(2_000, false));
        assert_eq!(window.bars_remaining, Some(1));
        assert!(window.confirmed_bar(3_000, true));
        assert_eq!(window.expiry.unwrap().reason, ExpiryReason::BarLimit);
    }

    #[test]
    fn requires_a_limit_and_rejects_deadline_overflow() {
        assert!(EntryWindow::new(0, 0, 0).is_none());
        assert!(EntryWindow::new(i64::MAX, 1, 0).is_none());
    }

    #[test]
    fn decisions_cannot_precede_the_latest_confirmed_bar() {
        let mut window = EntryWindow::new(1_000, 1, 0).unwrap();
        assert!(!window.accept(999));
        assert!(!window.dismiss(999));
        assert!(window.confirmed_bar(2_000, true));
        assert!(!window.accept(1_999));
        assert_eq!(window.decision, Decision::Pending);
    }

    #[test]
    fn rules_seed_independently_and_consume_edges_during_an_open_window() {
        let mut first = RuleMonitor::default();
        let mut second = RuleMonitor::default();
        assert!(!first.confirmed_bar(1, Some(false), Some(true), false, None));
        assert!(!second.confirmed_bar(1, Some(false), Some(true), false, None));
        assert!(first.confirmed_bar(2, Some(true), Some(true), true, None));
        assert!(second.confirmed_bar(2, Some(true), Some(true), true, None));
        let mut window = EntryWindow::new(2, 0, 3).unwrap();
        assert!(!first.confirmed_bar(3, Some(false), Some(true), true, Some(&mut window)));
        assert!(!first.confirmed_bar(4, Some(true), Some(true), true, Some(&mut window)));
        assert!(!first.confirmed_bar(5, Some(true), Some(true), true, Some(&mut window)));
        assert_eq!(window.expiry.unwrap().reason, ExpiryReason::BarLimit);
        assert!(!first.confirmed_bar(6, Some(true), Some(true), true, Some(&mut window)));
        assert!(!first.confirmed_bar(7, Some(false), Some(true), true, Some(&mut window)));
        assert!(first.confirmed_bar(8, Some(true), Some(true), true, Some(&mut window)));
    }

    #[test]
    fn unavailable_observations_interrupt_and_require_a_new_baseline() {
        let mut rule = RuleMonitor::default();
        assert!(!rule.confirmed_bar(1, Some(false), Some(true), false, None));
        assert!(rule.confirmed_bar(2, Some(true), Some(true), true, None));
        let mut window = EntryWindow::new(2, 1, 0).unwrap();
        assert!(window.accept(3));
        assert!(!rule.confirmed_bar(4, Some(false), None, true, Some(&mut window)));
        assert_eq!(window.decision, Decision::Accepted { at_ms: 3 });
        assert_eq!(
            window.expiry.unwrap().reason,
            ExpiryReason::MonitoringInterrupted
        );
        assert!(!rule.confirmed_bar(5, Some(true), Some(true), true, Some(&mut window)));
        assert!(!rule.confirmed_bar(6, Some(false), Some(true), true, Some(&mut window)));
        assert!(rule.confirmed_bar(7, Some(true), Some(true), true, Some(&mut window)));
    }

    #[test]
    fn interruption_and_deadline_use_effective_time() {
        let mut window = EntryWindow::new(1_000, 1, 0).unwrap();
        window.advance_time(70_000);
        window.interrupt(30_000);
        assert_eq!(
            window.expiry,
            Some(Expiry {
                at_ms: 30_000,
                reason: ExpiryReason::MonitoringInterrupted
            })
        );
        let mut window = EntryWindow::new(1_000, 1, 0).unwrap();
        window.interrupt(61_000);
        assert_eq!(window.expiry.unwrap().reason, ExpiryReason::TimeLimit);
    }

    #[test]
    fn warmup_and_duplicate_bars_do_not_change_a_persisted_window() {
        let mut rule = RuleMonitor::default();
        let mut window = EntryWindow::new(1, 0, 2).unwrap();
        assert!(!rule.confirmed_bar(2, Some(false), Some(false), false, Some(&mut window)));
        assert_eq!(window.bars_remaining, Some(2));
        assert!(!rule.confirmed_bar(2, None, None, true, Some(&mut window)));
        assert!(window.expiry.is_none());
        assert!(!rule.confirmed_bar(3, Some(true), Some(true), true, Some(&mut window)));
        assert_eq!(window.bars_remaining, Some(1));
    }
}
