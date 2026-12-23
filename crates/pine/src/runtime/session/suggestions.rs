use super::Session;
use crate::outputs::drawings::bind;
use crate::runtime::types::RuntimeContext;
use crate::runtime::value::RuntimeValue;
use crate::suggestion::{Observation, PARAMETERS};
use crate::syntax::ast::Argument;
use crate::{Diagnostic, DiagnosticCategory, SourceRange};

impl Session {
    pub(crate) fn suggestion_call(
        &mut self,
        arguments: &[Argument],
        range: SourceRange,
        context: &mut RuntimeContext,
    ) -> Result<RuntimeValue, Diagnostic> {
        let args = self.eval_args(arguments, context)?;
        if self.suggestions.is_none() || self.security_depth > 0 {
            return Ok(RuntimeValue::Void);
        }
        let values = bind(&args, &PARAMETERS);
        let error = |message: &str| {
            Diagnostic::error("PINE4100", DiagnosticCategory::Runtime, message, range)
        };
        let text = |name: &str| {
            values
                .get(name)
                .and_then(RuntimeValue::text_value)
                .ok_or_else(|| {
                    error("degenview.suggest() requires string identity and entry type.")
                })
        };
        let boolean = |name: &str| -> Result<Option<bool>, Diagnostic> {
            match values.get(name) {
                Some(RuntimeValue::Bool(value)) => Ok(Some(*value)),
                Some(RuntimeValue::Na) | None => Ok(None),
                _ => Err(error(
                    "degenview.suggest() requires boolean trigger and validity values.",
                )),
            }
        };
        let number = |name: &str| -> Result<Option<f64>, Diagnostic> {
            match values.get(name) {
                None | Some(RuntimeValue::Na) => Ok(None),
                Some(value @ (RuntimeValue::Float(_) | RuntimeValue::Int(_))) => Ok(value.number()),
                _ => Err(error("degenview.suggest() requires numeric prices.")),
            }
        };
        let limit = |name: &str, default: i64| -> Result<Option<i64>, Diagnostic> {
            match values.get(name) {
                None => Ok(Some(default)),
                Some(RuntimeValue::Na) => Ok(None),
                Some(RuntimeValue::Int(value)) if *value >= 0 => Ok(Some(*value)),
                _ => Err(error(
                    "degenview.suggest() requires nonnegative integer limits.",
                )),
            }
        };
        let id = text("id")?;
        let side = text("side")?;
        let entry_type = text("entry_type")?;
        let reason = match values.get("reason") {
            None | Some(RuntimeValue::Na) => "",
            Some(RuntimeValue::String(reason)) => reason,
            _ => return Err(error("degenview.suggest() requires a string reason.")),
        };
        if id.is_empty()
            || id.len() > 128
            || !matches!(side, "long" | "short")
            || !matches!(entry_type, "limit" | "market")
            || reason.len() > 1024
        {
            return Err(error(
                "degenview.suggest() has an invalid identity, side, entry type or reason.",
            ));
        }
        let observation = Observation {
            id: id.into(),
            side: side.into(),
            trigger: boolean("trigger")?,
            valid: boolean("valid")?,
            entry_type: entry_type.into(),
            entry: number("entry")?,
            stop_loss: number("stop_loss")?,
            take_profit: number("take_profit")?,
            ttl_minutes: limit("ttl_minutes", 30)?,
            max_bars: limit("max_bars", 0)?,
            reason: reason.into(),
        };
        if observation.ttl_minutes.is_some_and(|v| v > 525_600)
            || observation.max_bars.is_some_and(|v| v > 100_000)
            || (observation.ttl_minutes == Some(0) && observation.max_bars == Some(0))
        {
            return Err(error(
                "degenview.suggest() requires bounded expiry limits with at least one enabled.",
            ));
        }
        if let Some(sink) = &mut self.suggestions {
            sink.push(observation);
        }
        Ok(RuntimeValue::Void)
    }
}
