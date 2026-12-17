//! Price-alert webhooks: the message a trigger posts. The `{{placeholder}}` rules themselves
//! live in [`degenview_bars::alert_message`], which Pine's `alert()` shares.

use crate::model::alert::AlertTriggerEvent;
pub use degenview_bars::alert_message::*;

/// What an alert with a webhook but no message of its own posts: an empty message counts as none.
pub fn webhook_template(message: Option<&str>) -> &str {
    message
        .filter(|message| !message.is_empty())
        .unwrap_or(DEFAULT_PRICE_ALERT_TEMPLATE)
}

/// The placeholder values for a trigger. The candle supplies open/high/low/close/volume/time/
/// interval, so `{{close}}` is the bar's close and not the (possibly intrabar) value that
/// crossed the target; a catch-up event has no candle and leaves those placeholders in place.
pub fn context_for_event(event: &AlertTriggerEvent, now_ms: i64) -> AlertMessageContext {
    let candle = event.candle.as_ref();
    AlertMessageContext {
        ticker: Some(event.asset.instrument.canonical_symbol()),
        exchange: Some(event.asset.instrument.source.display_name().to_owned()),
        interval: candle.map(|candle| trading_view_interval(&candle.interval)),
        open: candle.map(|candle| candle.open),
        high: candle.map(|candle| candle.high),
        low: candle.map(|candle| candle.low),
        close: candle.map(|candle| candle.close),
        volume: candle.map(|candle| candle.volume),
        time_ms: candle.map(|candle| candle.open_time_ms),
        price: Some(event.observed_value),
        zone_low: None,
        zone_high: None,
        now_ms,
    }
}

/// The rendered webhook body for a trigger.
pub fn render_for_event(message: Option<&str>, event: &AlertTriggerEvent, now_ms: i64) -> String {
    render(webhook_template(message), &context_for_event(event, now_ms))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::alert::AlertEventOrigin;

    // 2024-05-01 13:45:30 UTC.
    const BAR: i64 = 1_714_571_130_000;

    fn context() -> AlertMessageContext {
        AlertMessageContext {
            ticker: Some("BTCUSDT".into()),
            exchange: Some("Binance".into()),
            interval: Some("60".into()),
            open: Some(100_000.5),
            high: Some(101_000.0),
            low: Some(0.000_002_78),
            close: Some(100_500.25),
            volume: Some(12.0),
            time_ms: Some(BAR),
            price: Some(100_500.25),
            zone_low: Some(100_000.0),
            zone_high: Some(101_000.0),
            now_ms: BAR + 60_000,
        }
    }

    #[test]
    fn every_documented_placeholder_resolves() {
        let all = SUPPORTED_PLACEHOLDERS
            .iter()
            .map(|name| format!("{name}={{{{{name}}}}}"))
            .collect::<Vec<_>>()
            .join(";");
        assert_eq!(
            render(&all, &context()),
            "ticker=BTCUSDT;exchange=Binance;open=100000.5;high=101000;low=0.00000278;\
             close=100500.25;volume=12;time=2024-05-01T13:45:30Z;timenow=2024-05-01T13:46:30Z;interval=60"
                .to_owned()
                + ";price=100500.25;zone_low=100000;zone_high=101000",
        );
        assert_eq!(
            render(DEFAULT_PRICE_ALERT_TEMPLATE, &context()),
            "BTCUSDT alert: 100500.25"
        );
    }

    #[test]
    fn unknown_unclosed_and_spaced_tokens_stay_as_written() {
        let context = context();
        for text in [
            "{{plot_0}}",
            "{{strategy.position_size}}",
            "{{ close }}",
            "{{close",
            "{{}}",
            "}}{{",
            "{{CLOSE}}",
            "{close}",
            "no tokens",
            "",
        ] {
            assert_eq!(render(text, &context), text, "{text:?}");
        }
    }

    #[test]
    fn a_value_the_trigger_did_not_carry_is_left_as_the_literal_placeholder() {
        let sparse = AlertMessageContext {
            ticker: Some("X".into()),
            now_ms: BAR,
            ..Default::default()
        };
        assert_eq!(
            render(
                "{{ticker}} {{open}} {{time}} {{interval}} {{timenow}}",
                &sparse
            ),
            "X {{open}} {{time}} {{interval}} 2024-05-01T13:45:30Z"
        );
    }

    #[test]
    fn substituted_values_are_never_rescanned() {
        let tricky = AlertMessageContext {
            ticker: Some("{{close}}".into()),
            close: Some(1.0),
            now_ms: 0,
            ..Default::default()
        };
        assert_eq!(render("{{ticker}} {{close}}", &tricky), "{{close}} 1");
        // A brace right before a token does not hide it.
        assert_eq!(render("{{{{close}}", &tricky), "{{1");
        assert_eq!(render("{{{close}}}", &tricky), "{1}");
    }

    #[test]
    fn text_around_tokens_and_unicode_survive() {
        let context = context();
        assert_eq!(
            render(
                "🚀 {{ticker}} → {{close}}€\n{\"k\":\"{{ticker}}\"}",
                &context
            ),
            "🚀 BTCUSDT → 100500.25€\n{\"k\":\"BTCUSDT\"}"
        );
    }

    #[test]
    fn numbers_are_plain_decimals() {
        assert_eq!(number(100_000.5), "100000.5");
        assert_eq!(number(0.000_002_78), "0.00000278");
        assert_eq!(number(12.0), "12");
        assert_eq!(number(-1.5), "-1.5");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(1e21), "1000000000000000000000");
        assert_eq!(number(1.0 / 3.0), "0.333333333333");
        assert_eq!(
            number(121_480.37),
            "121480.37",
            "no float noise from fixed places"
        );
        assert_eq!(number(83_356.01), "83356.01");
        assert_eq!(number(f64::NAN), "");
        assert_eq!(number(f64::INFINITY), "");
        let infinite = AlertMessageContext {
            close: Some(f64::INFINITY),
            now_ms: 0,
            ..Default::default()
        };
        assert_eq!(render("[{{close}}]", &infinite), "[]");
    }

    #[test]
    fn timestamps_are_iso_8601_utc() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(BAR), "2024-05-01T13:45:30Z");
        assert_eq!(timestamp(-1_000), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn intervals_map_to_trading_views_names() {
        for (ours, theirs) in [
            ("1m", "1"),
            ("15m", "15"),
            ("1h", "60"),
            ("4h", "240"),
            ("1d", "D"),
            ("3d", "3D"),
            ("1w", "W"),
            ("1M", "M"),
            ("3M", "3M"),
            ("1Y", "12M"),
            ("weird", "weird"),
            ("", ""),
            ("m", "m"),
        ] {
            assert_eq!(trading_view_interval(ours), theirs, "{ours}");
        }
    }

    fn trigger(origin: AlertEventOrigin, timestamp_ms: i64) -> AlertTriggerEvent {
        use crate::model::alert::{
            AlertAsset, AlertCandleSnapshot, AlertDeliveryRecord, PriceUnit,
        };
        use degenview_market_core::{DataSource, InstrumentId};
        AlertTriggerEvent {
            id: 1,
            alert_id: 2,
            asset: AlertAsset::new(
                InstrumentId::new(DataSource::Binance, "BTCUSDT"),
                "BTC",
                "Bitcoin",
            ),
            observed_value: 70_050.0,
            target: 70_000.0,
            unit: PriceUnit::Quote,
            timestamp_ms,
            quote_fingerprint: "f".into(),
            origin,
            delivery: AlertDeliveryRecord::default(),
            sound: None,
            candle: Some(AlertCandleSnapshot {
                open_time_ms: 1_714_571_130_000,
                open: 69_900.0,
                high: 70_100.0,
                low: 69_800.0,
                close: 70_020.5,
                volume: 12.0,
                interval: "1h".into(),
            }),
        }
    }

    #[test]
    fn an_empty_alert_message_falls_back_to_the_default_template() {
        assert_eq!(webhook_template(None), "{{ticker}} alert: {{close}}");
        assert_eq!(webhook_template(Some("")), "{{ticker}} alert: {{close}}");
        assert_eq!(webhook_template(Some("BUY {{ticker}}")), "BUY {{ticker}}");
    }

    #[test]
    fn close_is_the_candles_close_and_catch_up_events_keep_their_placeholders() {
        let event = trigger(AlertEventOrigin::Live, 0);
        assert_eq!(
            render_for_event(None, &event, BAR),
            "BTCUSDT alert: 70020.5",
            "the bar's close, not the 70050 that crossed the target"
        );
        assert_eq!(
            render_for_event(
                Some("{{exchange}} {{open}} {{interval}} {{time}}"),
                &event,
                BAR
            ),
            "Binance 69900 60 2024-05-01T13:45:30Z"
        );
        let mut catch_up = trigger(AlertEventOrigin::CatchUp, 0);
        catch_up.candle = None;
        assert_eq!(
            render_for_event(Some("{{ticker}} {{close}} {{time}}"), &catch_up, BAR),
            "BTCUSDT {{close}} {{time}}"
        );
    }
}
