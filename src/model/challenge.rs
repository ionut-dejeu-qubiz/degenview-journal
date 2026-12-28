//! Configurable rules and progress for simulated trading challenges.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawdownReference {
    #[default]
    Static,
    EndOfDayBalance,
    IntradayEquity,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsistencyBasis {
    #[default]
    TotalProfit,
    PositiveDaysProfit,
    ProfitTarget,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyLossEffect {
    #[default]
    HardBreach,
    SessionLock,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChallengePhaseRules {
    pub name: String,
    pub initial_balance: f64,
    pub profit_target_pct: Option<f64>,
    pub max_daily_loss_pct: Option<f64>,
    pub max_overall_loss_pct: Option<f64>,
    /// Optional ceiling for a trailing loss floor, expressed above initial capital in percent.
    #[serde(default)]
    pub overall_floor_cap_pct: Option<f64>,
    #[serde(default)]
    pub breach_on_touch: bool,
    #[serde(default)]
    pub daily_loss_effect: DailyLossEffect,
    #[serde(default)]
    pub drawdown: DrawdownReference,
    pub consistency_cap_pct: Option<f64>,
    #[serde(default)]
    pub consistency_basis: ConsistencyBasis,
    pub minimum_trading_days: u16,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    /// Local wall-clock minute at which the provider starts a new risk day.
    #[serde(default)]
    pub daily_reset_minute: u16,
}

fn default_timezone() -> String {
    "Europe/Prague".to_owned()
}

impl ChallengePhaseRules {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty() {
            return Err("phase name is empty");
        }
        if !self.initial_balance.is_finite() || self.initial_balance <= 0.0 {
            return Err("initial balance must be positive and finite");
        }
        if self.timezone.trim().is_empty() || self.daily_reset_minute >= 24 * 60 {
            return Err("daily reset timezone or time is invalid");
        }
        for (name, value) in [
            ("profit target", self.profit_target_pct),
            ("daily loss", self.max_daily_loss_pct),
            ("overall loss", self.max_overall_loss_pct),
            ("overall floor cap", self.overall_floor_cap_pct),
            ("consistency cap", self.consistency_cap_pct),
        ] {
            if value.is_some_and(|pct| !pct.is_finite() || !(0.0..=100.0).contains(&pct)) {
                return Err(match name {
                    "profit target" => "profit target must be from 0 to 100 percent",
                    "daily loss" => "daily loss must be from 0 to 100 percent",
                    "overall loss" => "overall loss must be from 0 to 100 percent",
                    _ => "consistency cap must be from 0 to 100 percent",
                });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChallengePreset {
    pub id: String,
    pub name: String,
    pub source_url: Option<String>,
    pub verified_at: Option<i64>,
    pub phases: Vec<ChallengePhaseRules>,
}

/// Built-in presets with parameters checked against the providers' published rules.
pub fn verified_presets() -> Vec<ChallengePreset> {
    let phase = |name: &str,
                 initial_balance: f64,
                 target: Option<f64>,
                 daily: Option<f64>,
                 overall: Option<f64>,
                 drawdown,
                 days,
                 consistency,
                 basis,
                 tz: &str| ChallengePhaseRules {
        name: name.into(),
        initial_balance,
        profit_target_pct: target,
        max_daily_loss_pct: daily,
        max_overall_loss_pct: overall,
        drawdown,
        overall_floor_cap_pct: None,
        breach_on_touch: false,
        daily_loss_effect: DailyLossEffect::HardBreach,
        consistency_cap_pct: consistency,
        consistency_basis: basis,
        minimum_trading_days: days,
        timezone: tz.into(),
        daily_reset_minute: 0,
    };
    vec![
        ChallengePreset {
            id: "ftmo-2-step-standard".into(),
            name: "FTMO 2-Step Standard".into(),
            source_url: Some("https://ftmo.com/en/trading-objectives/".into()),
            verified_at: Some(1_798_416_000_000),
            phases: vec![
                phase(
                    "Challenge",
                    100_000.0,
                    Some(10.0),
                    Some(5.0),
                    Some(10.0),
                    DrawdownReference::Static,
                    4,
                    None,
                    ConsistencyBasis::TotalProfit,
                    "Europe/Prague",
                ),
                phase(
                    "Verification",
                    100_000.0,
                    Some(5.0),
                    Some(5.0),
                    Some(10.0),
                    DrawdownReference::Static,
                    4,
                    None,
                    ConsistencyBasis::TotalProfit,
                    "Europe/Prague",
                ),
            ],
        },
        ChallengePreset {
            id: "ftmo-1-step".into(),
            name: "FTMO 1-Step".into(),
            source_url: Some("https://ftmo.com/en/trading-objectives/".into()),
            verified_at: Some(1_798_416_000_000),
            phases: vec![phase(
                "Challenge",
                100_000.0,
                Some(10.0),
                Some(3.0),
                Some(10.0),
                DrawdownReference::EndOfDayBalance,
                0,
                Some(50.0),
                ConsistencyBasis::PositiveDaysProfit,
                "Europe/Prague",
            )],
        },
        ChallengePreset {
            id: "fundednext-stellar-2-step".into(),
            name: "FundedNext Stellar 2-Step".into(),
            source_url: Some(
                "https://help.fundednext.com/en/articles/17255124-stellar-2-step-challenge".into(),
            ),
            verified_at: Some(1_798_416_000_000),
            phases: vec![
                phase(
                    "Phase 1",
                    100_000.0,
                    Some(8.0),
                    Some(5.0),
                    Some(10.0),
                    DrawdownReference::Static,
                    5,
                    None,
                    ConsistencyBasis::TotalProfit,
                    "UTC",
                ),
                phase(
                    "Phase 2",
                    100_000.0,
                    Some(5.0),
                    Some(5.0),
                    Some(10.0),
                    DrawdownReference::Static,
                    5,
                    None,
                    ConsistencyBasis::TotalProfit,
                    "UTC",
                ),
            ],
        },
        ChallengePreset {
            id: "topstep-50k-combine".into(),
            name: "Topstep 50K Trading Combine".into(),
            source_url: Some(
                "https://help.topstep.com/en/articles/8284197-trading-combine-parameters".into(),
            ),
            verified_at: Some(1_798_416_000_000),
            phases: vec![ChallengePhaseRules {
                daily_reset_minute: 17 * 60,
                ..phase(
                    "Trading Combine",
                    50_000.0,
                    Some(6.0),
                    None,
                    Some(4.0),
                    DrawdownReference::EndOfDayBalance,
                    2,
                    Some(55.0),
                    ConsistencyBasis::ProfitTarget,
                    "America/Chicago",
                )
            }],
        },
    ]
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChallengeStatus {
    #[default]
    Active,
    Passed,
    Failed,
    Abandoned,
    Archived,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChallengeAttempt {
    pub id: u64,
    pub name: String,
    pub preset_id: String,
    pub rules: ChallengePreset,
    pub phase_index: usize,
    #[serde(default)]
    pub phase_passed: bool,
    pub paper_account_id: u64,
    #[serde(default)]
    pub paper_account_ids: Vec<u64>,
    pub status: ChallengeStatus,
    pub created_at: i64,
    pub completed_at: Option<i64>,
    pub first_breach: Option<ChallengeBreach>,
    #[serde(default)]
    pub last_observation: Option<ChallengeObservation>,
    #[serde(default)]
    pub monitoring_gap: bool,
    #[serde(default)]
    pub monitoring_gaps: Vec<ChallengeMonitoringGap>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChallengeMonitoringGap {
    pub started_at: i64,
    pub reason: String,
    pub recovered_at: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ChallengeBreach {
    pub rule: String,
    pub observed_at: i64,
    pub equity: f64,
    pub floor: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ChallengeObservation {
    pub balance: f64,
    pub equity: f64,
    pub closed_profit: f64,
    pub day_profit: f64,
    pub positive_days_profit: f64,
    pub best_day_profit: f64,
    pub trading_days: u16,
    pub session_balance: f64,
    pub high_eod_balance: f64,
    pub high_equity: f64,
    pub all_positions_closed: bool,
    #[serde(default)]
    pub equity_available: bool,
    #[serde(default)]
    pub balance_available: bool,
    #[serde(default)]
    pub session_balance_available: bool,
    #[serde(default)]
    pub high_eod_balance_available: bool,
    #[serde(default)]
    pub high_equity_available: bool,
    #[serde(default)]
    pub day_history_available: bool,
    #[serde(default)]
    pub session_start_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveState {
    #[default]
    Unavailable,
    InProgress,
    Met,
    Warning,
    TemporaryLock,
    Breached,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ChallengeProgress {
    pub profit_target: ObjectiveState,
    pub daily_loss: ObjectiveState,
    pub overall_loss: ObjectiveState,
    pub trading_days: ObjectiveState,
    pub consistency: ObjectiveState,
    pub daily_floor: Option<f64>,
    pub overall_floor: Option<f64>,
    pub daily_buffer: Option<f64>,
    pub overall_buffer: Option<f64>,
}

/// Evaluates one observation. Missing or invalid observations remain unavailable and cannot pass.
pub fn evaluate(
    rules: &ChallengePhaseRules,
    observation: ChallengeObservation,
) -> ChallengeProgress {
    let mut progress = ChallengeProgress::default();
    if rules.validate().is_err() {
        return progress;
    }
    let finite = |value: f64| value.is_finite();
    if let Some(limit) = rules.max_daily_loss_pct {
        if observation.equity_available
            && observation.session_balance_available
            && finite(observation.equity)
            && finite(observation.session_balance)
        {
            let floor = observation.session_balance - rules.initial_balance * limit / 100.0;
            progress.daily_floor = Some(floor);
            let buffer = observation.equity - floor;
            progress.daily_buffer = Some(buffer);
            progress.daily_loss = if if rules.breach_on_touch {
                buffer <= 0.0
            } else {
                buffer < 0.0
            } {
                match rules.daily_loss_effect {
                    DailyLossEffect::HardBreach => ObjectiveState::Breached,
                    DailyLossEffect::SessionLock => ObjectiveState::TemporaryLock,
                }
            } else {
                ObjectiveState::InProgress
            };
        }
    }
    if let Some(limit) = rules.max_overall_loss_pct {
        let reference = match rules.drawdown {
            DrawdownReference::Static => Some(rules.initial_balance),
            DrawdownReference::EndOfDayBalance if observation.high_eod_balance_available => {
                Some(observation.high_eod_balance.max(rules.initial_balance))
            }
            DrawdownReference::EndOfDayBalance => None,
            DrawdownReference::IntradayEquity if observation.high_equity_available => {
                Some(observation.high_equity.max(rules.initial_balance))
            }
            DrawdownReference::IntradayEquity => None,
        };
        if observation.equity_available
            && finite(observation.equity)
            && reference.is_some_and(finite)
        {
            let mut floor =
                reference.unwrap_or(rules.initial_balance) - rules.initial_balance * limit / 100.0;
            if let Some(cap) = rules.overall_floor_cap_pct {
                floor = floor.min(rules.initial_balance * (1.0 + cap / 100.0));
            }
            progress.overall_floor = Some(floor);
            let buffer = observation.equity - floor;
            progress.overall_buffer = Some(buffer);
            progress.overall_loss = if if rules.breach_on_touch {
                buffer <= 0.0
            } else {
                buffer < 0.0
            } {
                ObjectiveState::Breached
            } else {
                ObjectiveState::InProgress
            };
        }
    }
    if let Some(target) = rules.profit_target_pct
        && observation.balance_available
        && finite(observation.closed_profit)
    {
        let configured = rules.initial_balance * target / 100.0;
        let adjusted = if rules.consistency_basis == ConsistencyBasis::ProfitTarget
            && let Some(cap) = rules.consistency_cap_pct.filter(|cap| *cap > 0.0)
            && finite(observation.best_day_profit)
        {
            configured.max(observation.best_day_profit / (cap / 100.0))
        } else {
            configured
        };
        let reached = observation.closed_profit >= adjusted;
        progress.profit_target = if reached && observation.all_positions_closed {
            ObjectiveState::Met
        } else {
            ObjectiveState::InProgress
        };
    }
    if observation.day_history_available {
        progress.trading_days = if observation.trading_days >= rules.minimum_trading_days {
            ObjectiveState::Met
        } else {
            ObjectiveState::InProgress
        };
    }
    if let Some(cap) = rules.consistency_cap_pct {
        if !observation.day_history_available {
            return progress;
        }
        let denominator = match rules.consistency_basis {
            ConsistencyBasis::TotalProfit => Some(observation.closed_profit),
            ConsistencyBasis::PositiveDaysProfit => Some(observation.positive_days_profit),
            ConsistencyBasis::ProfitTarget => rules.profit_target_pct.map(|pct| {
                (rules.initial_balance * pct / 100.0)
                    .max(observation.best_day_profit / (cap / 100.0))
            }),
        };
        if let Some(denominator) = denominator.filter(|value| finite(*value) && *value > 0.0)
            && finite(observation.best_day_profit)
        {
            let ratio_pct = observation.best_day_profit / denominator * 100.0;
            progress.consistency = if ratio_pct <= cap {
                ObjectiveState::Met
            } else {
                ObjectiveState::Warning
            };
        }
    }
    progress
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> ChallengePhaseRules {
        ChallengePhaseRules {
            name: "Challenge".into(),
            initial_balance: 100_000.0,
            profit_target_pct: Some(10.0),
            max_daily_loss_pct: Some(5.0),
            max_overall_loss_pct: Some(10.0),
            overall_floor_cap_pct: None,
            breach_on_touch: false,
            daily_loss_effect: DailyLossEffect::HardBreach,
            drawdown: DrawdownReference::Static,
            consistency_cap_pct: None,
            consistency_basis: ConsistencyBasis::TotalProfit,
            minimum_trading_days: 4,
            timezone: default_timezone(),
            daily_reset_minute: 0,
        }
    }

    #[test]
    fn floors_use_balance_reference_and_breach_only_below() {
        let exact = evaluate(
            &rules(),
            ChallengeObservation {
                balance: 95_000.0,
                equity: 95_000.0,
                session_balance: 100_000.0,
                high_eod_balance: 100_000.0,
                high_equity: 100_000.0,
                equity_available: true,
                session_balance_available: true,
                high_eod_balance_available: true,
                high_equity_available: true,
                ..Default::default()
            },
        );
        assert_eq!(exact.daily_loss, ObjectiveState::InProgress);
        assert_eq!(exact.overall_loss, ObjectiveState::InProgress);
        let below = evaluate(
            &rules(),
            ChallengeObservation {
                equity: 94_999.0,
                session_balance: 100_000.0,
                high_eod_balance: 100_000.0,
                high_equity: 100_000.0,
                equity_available: true,
                session_balance_available: true,
                high_eod_balance_available: true,
                high_equity_available: true,
                ..Default::default()
            },
        );
        assert_eq!(below.daily_loss, ObjectiveState::Breached);
    }

    #[test]
    fn pass_requires_closed_positions_and_consistency_needs_positive_denominator() {
        let mut r = rules();
        r.consistency_cap_pct = Some(50.0);
        let p = evaluate(
            &r,
            ChallengeObservation {
                closed_profit: 10_000.0,
                best_day_profit: 6_000.0,
                trading_days: 4,
                all_positions_closed: false,
                balance_available: true,
                day_history_available: true,
                ..Default::default()
            },
        );
        assert_eq!(p.profit_target, ObjectiveState::InProgress);
        assert_eq!(p.consistency, ObjectiveState::Warning);
        let p = evaluate(&r, ChallengeObservation::default());
        assert_eq!(p.consistency, ObjectiveState::Unavailable);
    }

    #[test]
    fn missing_reset_and_equity_data_cannot_report_a_daily_or_trailing_breach() {
        let mut r = rules();
        r.drawdown = DrawdownReference::EndOfDayBalance;
        let progress = evaluate(
            &r,
            ChallengeObservation {
                equity: 1.0,
                balance_available: true,
                equity_available: true,
                ..Default::default()
            },
        );
        assert_eq!(progress.daily_loss, ObjectiveState::Unavailable);
        assert_eq!(progress.overall_loss, ObjectiveState::Unavailable);
    }
}
