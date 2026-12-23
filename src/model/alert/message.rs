//! Price-alert webhooks: the message a trigger posts. The `{{placeholder}}` rules themselves
//! live in [`degenview_bars::alert_message`], which Pine's `alert()` shares.

use crate::model::alert::{AlertAsset, AlertTriggerEvent, PriceUnit};
pub use degenview_bars::alert_message::*;

/// The placeholders a price alert has a value for, which its editor offers. It watches a price and
/// no bars, so the others a script's alert fills (`{{open}}`, `{{time}}`, `{{interval}}`, …) have
/// no value here and stay as written.
pub const PRICE_ALERT_PLACEHOLDERS: [&str; 4] = ["ticker", "exchange", "close", "timenow"];

/// What an alert with a webhook but no message of its own posts: an empty message counts as none.
pub fn webhook_template(message: Option<&str>) -> &str {
    message
        .filter(|message| !message.is_empty())
        .unwrap_or(DEFAULT_PRICE_ALERT_TEMPLATE)
}

/// The placeholder values of an alert on `asset` at `price`, in the alert's own `unit`: for a
/// trigger the price that crossed the target, which is what `{{close}}` is. The editor's example
/// is made here too, so it never shows a value the alert would not send.
pub fn price_alert_context(
    asset: &AlertAsset,
    unit: PriceUnit,
    price: Option<f64>,
    now_ms: i64,
) -> AlertMessageContext {
    let close = price.map(|price| match unit {
        PriceUnit::Quote => price,
        PriceUnit::Converted(_) => unit.plain_price_text(asset, price).parse().unwrap_or(price),
    });
    AlertMessageContext {
        ticker: Some(asset.instrument.canonical_symbol()),
        exchange: Some(asset.source().display_name().to_owned()),
        close,
        price,
        zone_low: None,
        zone_high: None,
        now_ms,
        ..AlertMessageContext::default()
    }
}

/// The rendered webhook body for a trigger.
pub fn render_for_event(message: Option<&str>, event: &AlertTriggerEvent, now_ms: i64) -> String {
    let context = price_alert_context(&event.asset, event.unit, Some(event.observed_value), now_ms);
    render(webhook_template(message), &context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::alert::AlertCurrency;
    use degenview_market_core::{DataSource, InstrumentId};

    // 2024-05-01 13:45:30 UTC.
    const NOW: i64 = 1_714_571_130_000;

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
    fn a_price_alert_fills_exactly_the_placeholders_it_offers() {
        let context = price_alert_context(&btc(), PriceUnit::Quote, Some(70_050.5), NOW);
        for name in SUPPORTED_PLACEHOLDERS {
            let token = format!("{{{{{name}}}}}");
            assert_eq!(
                render(&token, &context) != token,
                PRICE_ALERT_PLACEHOLDERS.contains(&name),
                "{token}"
            );
        }
        assert_eq!(
            render("{{exchange}} {{ticker}} {{close}} {{timenow}}", &context),
            "Binance BTCUSDT 70050.5 2024-05-01T13:45:30Z"
        );
    }

    #[test]
    fn close_is_the_quote_without_float_noise_and_a_converted_price_as_shown() {
        let close = |unit, price| {
            render(
                "{{close}}",
                &price_alert_context(&btc(), unit, Some(price), NOW),
            )
        };
        assert_eq!(close(PriceUnit::Quote, 1.084_567), "1.084567");
        assert_eq!(close(PriceUnit::Quote, 151.37 * 3.0), "454.11");
        assert_eq!(
            close(
                PriceUnit::Converted(AlertCurrency::Eur),
                83_356.009_999_999_98
            ),
            "83356.01"
        );
    }
}

