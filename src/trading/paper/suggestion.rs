//! A Paper ticket's immutable connection to an accepted suggestion.
//!
//! This is only the ticket/review binding. The monitor still checks the current feed and the
//! Paper host commits the order and link together; a prepared ticket alone cannot submit.

use crate::host::paper::{PaperHost, PaperHostError};
use crate::model::broker::venue::TradingVenue;
use crate::model::paper::PaperOrderRequest;
use crate::model::trade_suggestion::{
    Decision, EntryType, Side as SuggestionSide, SignalKey, SignalTerms, Suggestion,
};
use crate::trading::draft::TradeDraft;
use crate::trading::model::{OrderClass, TimeInForce};
use degenview_brokers::{MarketRef, Side};
use degenview_market_core::{DataSource, InstrumentId};

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub(crate) enum SuggestionTicketError {
    #[error("the suggestion is no longer eligible")]
    Ineligible,
    #[error("the chart, market, account or venue changed")]
    ContextChanged,
    #[error("the order no longer matches the suggestion's side or order type")]
    OrderChanged,
    #[error("both protective prices are required")]
    MissingProtection,
    #[error("the reviewed order changed")]
    ReviewChanged,
    #[error("the Paper order is incomplete or invalid")]
    InvalidDraft,
    #[error(transparent)]
    Paper(#[from] PaperHostError),
}

pub(crate) struct TicketContext<'a> {
    pub venue: TradingVenue,
    pub market: &'a MarketRef,
    pub chart_id: u64,
    pub account_id: u64,
    pub now_ms: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct SuggestionTicket {
    key: SignalKey,
    market: MarketRef,
    chart_id: u64,
    account_id: u64,
    original: SignalTerms,
    accepted_at_ms: i64,
    pub draft: TradeDraft,
}

#[derive(Clone, Debug)]
pub(crate) struct SuggestionReview {
    key: SignalKey,
    chart_id: u64,
    accepted_at_ms: i64,
    draft: TradeDraft,
    request: PaperOrderRequest,
}

impl SuggestionTicket {
    pub(crate) fn key(&self) -> &SignalKey {
        &self.key
    }

    pub(crate) fn original_terms(&self) -> &SignalTerms {
        &self.original
    }

    pub(crate) fn market(&self) -> &MarketRef {
        &self.market
    }
    /// Only accepted, still-open suggestions can stage a ticket. This is not a feed freshness
    /// proof: the monitor and store check it again when the order is committed.
    pub(crate) fn prepare(
        entry: &Suggestion,
        market: MarketRef,
        chart_id: u64,
        account_id: u64,
        now_ms: i64,
    ) -> Result<Self, SuggestionTicketError> {
        let Decision::Accepted { at_ms } = entry.window.decision else {
            return Err(SuggestionTicketError::Ineligible);
        };
        if entry.window.expiry.is_some()
            || entry
                .window
                .deadline_ms
                .is_some_and(|deadline| now_ms >= deadline)
            || now_ms < at_ms
            || now_ms < entry.window.last_bar_ms
            || entry.paper_link.is_some()
            || !entry.terms.prices.valid_for(entry.terms.side)
        {
            return Err(SuggestionTicketError::Ineligible);
        }
        let source = DataSource::from_watchlist_slug(&market.source)
            .ok_or(SuggestionTicketError::ContextChanged)?;
        if InstrumentId::new(source, &market.symbol).key() != entry.key.run.listing {
            return Err(SuggestionTicketError::ContextChanged);
        }
        let side = match entry.terms.side {
            SuggestionSide::Long => Side::Buy,
            SuggestionSide::Short => Side::Sell,
        };
        let mut draft = TradeDraft::new(side);
        draft.class = match entry.terms.entry_type {
            EntryType::Limit => OrderClass::Limit,
            EntryType::Market => OrderClass::Market,
        };
        if draft.class == OrderClass::Limit {
            draft.price_text = entry.terms.prices.entry.to_string();
        }
        draft.bracket = true;
        draft.stop_loss_text = entry.terms.prices.stop_loss.to_string();
        draft.take_profit_text = entry.terms.prices.take_profit.to_string();
        Ok(Self {
            key: entry.key.clone(),
            market,
            chart_id,
            account_id,
            original: entry.terms.clone(),
            accepted_at_ms: at_ms,
            draft,
        })
    }

    /// Checks the context and frozen identity without changing the editable price or size fields.
    pub(crate) fn validate(
        &self,
        entry: &Suggestion,
        context: &TicketContext<'_>,
    ) -> Result<(), SuggestionTicketError> {
        if context.venue != TradingVenue::Paper
            || self.market != *context.market
            || self.chart_id != context.chart_id
            || self.account_id != context.account_id
        {
            return Err(SuggestionTicketError::ContextChanged);
        }
        if self.key != entry.key
            || self.original != entry.terms
            || entry.window.decision
                != (Decision::Accepted {
                    at_ms: self.accepted_at_ms,
                })
            || entry.window.expiry.is_some()
            || entry
                .window
                .deadline_ms
                .is_some_and(|deadline| context.now_ms >= deadline)
            || context.now_ms < self.accepted_at_ms
            || context.now_ms < entry.window.last_bar_ms
            || entry.paper_link.is_some()
        {
            return Err(SuggestionTicketError::Ineligible);
        }
        let expected_side = match self.original.side {
            SuggestionSide::Long => Side::Buy,
            SuggestionSide::Short => Side::Sell,
        };
        let expected_class = match self.original.entry_type {
            EntryType::Limit => OrderClass::Limit,
            EntryType::Market => OrderClass::Market,
        };
        if self.draft.side != expected_side
            || self.draft.class != expected_class
            || self.draft.spend_in_quote
            || self.draft.post_only
            || self.draft.reduce_only
            || !matches!(
                self.draft.tif,
                TimeInForce::Day | TimeInForce::GoodTilCancelled
            )
        {
            return Err(SuggestionTicketError::OrderChanged);
        }
        if !self.draft.bracket
            || self.draft.stop_loss_text.trim().is_empty()
            || self.draft.take_profit_text.trim().is_empty()
        {
            return Err(SuggestionTicketError::MissingProtection);
        }
        Ok(())
    }

    /// Validate through the ordinary Paper ticket and capture the values shown in the review.
    pub(crate) fn review(
        &self,
        entry: &Suggestion,
        context: &TicketContext<'_>,
        host: &PaperHost,
    ) -> Result<SuggestionReview, SuggestionTicketError> {
        let request = self.checked_request(entry, context, host)?;
        Ok(SuggestionReview {
            key: self.key.clone(),
            chart_id: self.chart_id,
            accepted_at_ms: self.accepted_at_ms,
            draft: self.draft.clone(),
            request,
        })
    }

    /// Revalidate the very same draft, account and Paper rules immediately before queueing it.
    pub(crate) fn submission_request(
        &self,
        review: &SuggestionReview,
        entry: &Suggestion,
        context: &TicketContext<'_>,
        host: &PaperHost,
    ) -> Result<PaperOrderRequest, SuggestionTicketError> {
        if self.key != review.key
            || self.chart_id != review.chart_id
            || self.accepted_at_ms != review.accepted_at_ms
            || self.draft != review.draft
        {
            return Err(SuggestionTicketError::ReviewChanged);
        }
        let request = self.checked_request(entry, context, host)?;
        if request != review.request {
            return Err(SuggestionTicketError::ReviewChanged);
        }
        Ok(request)
    }

    fn checked_request(
        &self,
        entry: &Suggestion,
        context: &TicketContext<'_>,
        host: &PaperHost,
    ) -> Result<PaperOrderRequest, SuggestionTicketError> {
        self.validate(entry, context)?;
        if host.load_failed() {
            return Err(host
                .last_error()
                .cloned()
                .unwrap_or(PaperHostError::StoreUnavailable)
                .into());
        }
        if host.snapshot().selected_account_id != Some(self.account_id) {
            return Err(SuggestionTicketError::ContextChanged);
        }
        let (ticket, account) = super::backend::paper_ticket(host, &self.market, &self.draft)
            .ok_or(SuggestionTicketError::InvalidDraft)?;
        if account != self.account_id
            || !self.draft.missing().is_empty()
            || !ticket.issues().is_empty()
        {
            return Err(SuggestionTicketError::InvalidDraft);
        }
        let request = ticket
            .request(account)
            .ok_or(SuggestionTicketError::InvalidDraft)?;
        if request.take_profit.is_none()
            || request.stop_loss.is_none()
            || (self.draft.class == OrderClass::Limit && request.limit_price.is_none())
        {
            return Err(SuggestionTicketError::InvalidDraft);
        }
        host.check_order(request.clone())?;
        Ok(request)
    }
}

#[cfg(test)]
mod tests;
