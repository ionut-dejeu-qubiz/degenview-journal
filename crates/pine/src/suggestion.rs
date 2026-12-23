//! Opt-in, ordered observations produced by `degenview.suggest()`.

use crate::compiler::program::{CompiledProgram, ScriptType};
use crate::syntax::ast::{Argument, Expression, Literal, Statement};
use crate::syntax::traversal::for_each_call_with_args;
use crate::{Diagnostic, DiagnosticCategory};
use std::collections::{HashMap, HashSet};

pub(crate) const PARAMETERS: [&str; 11] = [
    "id",
    "side",
    "trigger",
    "valid",
    "entry_type",
    "entry",
    "stop_loss",
    "take_profit",
    "ttl_minutes",
    "max_bars",
    "reason",
];

/// A suggestion run cannot yet establish that secondary or viewport data is stable.
pub fn unsupported_input(program: &CompiledProgram) -> Option<crate::SourceRange> {
    fn expression(value: &Expression) -> Option<crate::SourceRange> {
        match value {
            Expression::Identifier(name, range)
                if matches!(
                    name.as_str(),
                    "chart.left_visible_bar_time" | "chart.right_visible_bar_time"
                ) =>
            {
                Some(*range)
            }
            Expression::Call { name, range, .. } if name.starts_with("request.") => Some(*range),
            _ => crate::syntax::traversal::children(value)
                .into_iter()
                .find_map(expression),
        }
    }
    fn block(statements: &[Statement]) -> Option<crate::SourceRange> {
        for statement in statements {
            if let Some(range) = crate::syntax::traversal::expressions(statement)
                .into_iter()
                .find_map(expression)
            {
                return Some(range);
            }
            if let Some(range) = crate::syntax::traversal::blocks_within(statement)
                .into_iter()
                .find_map(block)
            {
                return Some(range);
            }
        }
        None
    }
    block(&program.statements).or_else(|| {
        program
            .imports
            .iter()
            .filter_map(|import| import.library.as_deref())
            .find_map(unsupported_input)
    })
}

fn arguments(args: &[Argument]) -> Option<HashMap<&str, &Expression>> {
    let mut bound = HashMap::new();
    let mut position = 0;
    for arg in args {
        let name = match arg.name.as_deref() {
            Some(name) if PARAMETERS.contains(&name) => name,
            Some(_) => return None,
            None => {
                let name = *PARAMETERS.get(position)?;
                position += 1;
                name
            }
        };
        if bound.insert(name, &arg.value).is_some() {
            return None;
        }
    }
    Some(bound)
}

fn literal_string<'a>(value: Option<&&'a Expression>) -> Option<&'a str> {
    match value? {
        Expression::Literal(Literal::String(value), _) => Some(value),
        _ => None,
    }
}

pub fn rule_ids(statements: &[Statement]) -> Vec<String> {
    let mut ids = Vec::new();
    for_each_call_with_args(statements, &mut |name, args, _| {
        if name == "degenview.suggest"
            && let Some(bound) = arguments(args)
            && let Some(id) = literal_string(bound.get("id"))
        {
            ids.push(id.to_owned());
        }
    });
    ids
}

/// A suggestion call is a top-level statement so every rule is observed once per bar.
pub fn validate(statements: &[Statement], kind: ScriptType) -> Vec<Diagnostic> {
    let top_level: HashSet<_> = statements
        .iter()
        .filter_map(|statement| match statement {
            Statement::Expression(Expression::Call { name, range, .. })
                if name == "degenview.suggest" =>
            {
                Some(range.start.offset)
            }
            _ => None,
        })
        .collect();
    let mut ids = HashSet::new();
    let mut diagnostics = Vec::new();
    for_each_call_with_args(statements, &mut |name, args, range| {
        if name != "degenview.suggest" {
            return;
        }
        let mut fail = |message| {
            diagnostics.push(Diagnostic::error(
                "PINE3100",
                DiagnosticCategory::Semantic,
                message,
                range,
            ))
        };
        if kind == ScriptType::Library || !top_level.contains(&range.start.offset) {
            fail("degenview.suggest() must be a top-level statement in an indicator or strategy.");
        }
        let Some(bound) = arguments(args) else {
            fail("degenview.suggest() has an unknown or duplicate argument.");
            return;
        };
        if PARAMETERS[..8].iter().any(|name| !bound.contains_key(name)) {
            fail(
                "degenview.suggest() requires id, side, trigger, valid, entry_type, entry, stop_loss and take_profit.",
            );
        }
        match literal_string(bound.get("id")) {
            Some(id) if !id.is_empty() && id.len() <= 128 => {
                if !ids.insert(id.to_owned()) {
                    fail("Suggestion rule ids must be unique.");
                }
            }
            _ => fail("Suggestion rule id must be a nonempty string literal of at most 128 bytes."),
        }
        if !matches!(literal_string(bound.get("side")), Some("long" | "short")) {
            fail("Suggestion side must be the literal 'long' or 'short'.");
        }
        if !matches!(
            literal_string(bound.get("entry_type")),
            Some("limit" | "market")
        ) {
            fail("Suggestion entry type must be the literal 'limit' or 'market'.");
        }
        for field in ["trigger", "valid"] {
            if matches!(bound.get(field), Some(Expression::Literal(value, _)) if !matches!(value, Literal::Bool(_) | Literal::Na))
            {
                fail("Suggestion trigger and validity must be boolean.");
            }
        }
        for field in ["entry", "stop_loss", "take_profit"] {
            if matches!(bound.get(field), Some(Expression::Literal(value, _)) if !matches!(value, Literal::Int(_) | Literal::Float(_) | Literal::Na))
            {
                fail("Suggestion prices must be numeric.");
            }
        }
        for (field, maximum) in [("ttl_minutes", 525_600), ("max_bars", 100_000)] {
            if matches!(bound.get(field), Some(Expression::Literal(value, _)) if !matches!(value, Literal::Int(n) if (0..=maximum).contains(n)))
            {
                fail("Suggestion expiry limits must be bounded nonnegative integers.");
            }
        }
        if matches!(bound.get("reason"), Some(Expression::Literal(value, _)) if !matches!(value, Literal::String(text) if text.len() <= 1024))
        {
            fail("Suggestion reason must be text of at most 1024 bytes.");
        }
        if matches!(
            bound.get("ttl_minutes"),
            Some(Expression::Literal(Literal::Int(0), _))
        ) && matches!(
            bound.get("max_bars"),
            Some(Expression::Literal(Literal::Int(0), _))
        ) {
            fail("At least one suggestion expiry limit must be enabled.");
        }
    });
    diagnostics
}

/// A rule's scalar values on a successfully committed bar. Missing values are retained so a
/// consumer can interrupt monitoring instead of interpreting them as a false condition.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub id: String,
    pub side: String,
    pub trigger: Option<bool>,
    pub valid: Option<bool>,
    pub entry_type: String,
    pub entry: Option<f64>,
    pub stop_loss: Option<f64>,
    pub take_profit: Option<f64>,
    pub ttl_minutes: Option<i64>,
    pub max_bars: Option<i64>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarObservations {
    pub open_ms: i64,
    pub close_ms: i64,
    pub realtime: bool,
    /// The controller observed this close while following the settled feed.
    pub eligible_live: bool,
    pub rules: Vec<Observation>,
}

#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub bars: Vec<BarObservations>,
    /// True if the bound was exceeded. A consumer must treat continuity as lost.
    pub overflowed: bool,
    /// True if this update reconstructed history rather than continuing the previous run.
    pub rebuilt: bool,
}

const MAX_BARS: usize = 1024;
const MAX_RULES: usize = 256;

#[derive(Default)]
pub(crate) struct Sink {
    current: Vec<Observation>,
    current_overflowed: bool,
    bars: std::collections::VecDeque<BarObservations>,
    overflowed: bool,
}

impl Sink {
    pub fn restart(&mut self) {
        self.current.clear();
        self.current_overflowed = false;
        self.bars.clear();
        self.overflowed = false;
    }

    pub fn begin_bar(&mut self) {
        self.current.clear();
        self.current_overflowed = false;
    }

    pub fn push(&mut self, value: Observation) {
        if self.current.len() < MAX_RULES {
            self.current.push(value);
        } else {
            self.current_overflowed = true;
        }
    }

    pub fn commit(&mut self, open_ms: i64, close_ms: i64, realtime: bool) {
        self.overflowed |= self.current_overflowed;
        if self.bars.len() == MAX_BARS {
            self.bars.pop_front();
            self.overflowed = true;
        }
        self.bars.push_back(BarObservations {
            open_ms,
            close_ms,
            realtime,
            eligible_live: false,
            rules: std::mem::take(&mut self.current),
        });
    }

    pub fn mark_live(&mut self, open_ms: i64) {
        if let Some(bar) = self.bars.back_mut().filter(|bar| bar.open_ms == open_ms) {
            bar.eligible_live = true;
        }
    }

    pub fn take(&mut self, rebuilt: bool) -> Batch {
        Batch {
            bars: self.bars.drain(..).collect(),
            overflowed: std::mem::take(&mut self.overflowed),
            rebuilt,
        }
    }
}
