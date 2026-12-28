//! On-demand loading of local Paper reflections and their images.

use super::{PaperHost, PaperHostError};
use crate::model::paper::trade_journal::{
    DraftImage, JournalImageChange, PaperTradeJournal, TradeJournalAnchor,
};
use crate::service::notify::Notify;
use crate::service::work_queue::{self, Pending};
use crate::store::paper::decode_trade_png;

pub enum JournalImage {
    None,
    Ready(image::RgbaImage),
    Missing,
    Corrupt,
}

pub struct LoadedReflection {
    pub entry: PaperTradeJournal,
    pub image: JournalImage,
}

impl PaperHost {
    /// Publishes a completed worker write to views that cache Paper state.
    pub fn reflection_write_completed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Writes a description without doing SQLite work in the view's frame.
    pub fn save_trade_reflection_description(
        &self,
        account: u64,
        anchor: TradeJournalAnchor,
        description: String,
        notify: Option<Notify>,
    ) -> Result<Pending<Result<(), PaperHostError>>, PaperHostError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let store = self.store.clone();
        Ok(work_queue::start(notify, move || {
            store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)?
                .save_paper_trade_reflection(
                    account,
                    anchor,
                    Some(description),
                    JournalImageChange::Keep,
                )
                .map_err(|error| PaperHostError::Persistence(error.to_string()))
        }))
    }

    /// Removes an image on a worker, preserving the latest description in the transaction.
    pub fn remove_trade_reflection_image_async(
        &self,
        account: u64,
        anchor: TradeJournalAnchor,
        notify: Option<Notify>,
    ) -> Result<Pending<Result<(), PaperHostError>>, PaperHostError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let store = self.store.clone();
        Ok(work_queue::start(notify, move || {
            store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)?
                .remove_paper_trade_image(account, anchor)
                .map_err(|error| PaperHostError::Persistence(error.to_string()))
        }))
    }

    /// Validates and replaces an image on a worker, without overwriting newer text.
    pub fn replace_trade_reflection_image(
        &self,
        account: u64,
        anchor: TradeJournalAnchor,
        image: DraftImage,
        notify: Option<Notify>,
    ) -> Result<Pending<Result<(), PaperHostError>>, PaperHostError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let store = self.store.clone();
        Ok(work_queue::start(notify, move || {
            store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)?
                .replace_paper_trade_image(account, anchor, &image.png, image.captured_at)
                .map_err(|error| PaperHostError::Persistence(error.to_string()))
        }))
    }

    /// Fetches only the requested trade's reflections, and decodes images after releasing the
    /// store lock. A missing or unreadable image never hides the associated text.
    pub fn load_trade_reflections(
        &self,
        account: u64,
        trade_id: u64,
        notify: Option<Notify>,
    ) -> Result<Pending<Result<Vec<LoadedReflection>, PaperHostError>>, PaperHostError> {
        let trade = self
            .snapshot()
            .closed_trades
            .iter()
            .find(|trade| trade.account_id == account && trade.id == trade_id)
            .ok_or(PaperHostError::TradeNotFound)?;
        let anchors: Vec<_> = std::iter::once(TradeJournalAnchor::ClosedTrade(trade_id))
            .chain(
                trade
                    .entry_order_ids
                    .iter()
                    .flatten()
                    .copied()
                    .map(TradeJournalAnchor::Order),
            )
            .collect();
        Ok(self.load_reflections(account, anchors, notify))
    }

    /// Order history retains its own association even when an old position has unknown lineage.
    pub fn load_order_reflection(
        &self,
        account: u64,
        order_id: u64,
        notify: Option<Notify>,
    ) -> Result<Pending<Result<Vec<LoadedReflection>, PaperHostError>>, PaperHostError> {
        if !self
            .snapshot()
            .orders
            .iter()
            .any(|order| order.account_id == account && order.id == order_id)
        {
            return Err(PaperHostError::Engine(
                crate::model::paper::PaperTradingError::OrderNotFound,
            ));
        }
        Ok(self.load_reflections(account, vec![TradeJournalAnchor::Order(order_id)], notify))
    }

    /// Loads every entry-order reflection with verified lineage for an open position. An old
    /// position whose entry lineage is unknown intentionally produces an empty reflection list.
    pub fn load_position_reflections(
        &self,
        account: u64,
        instrument_key: &str,
        notify: Option<Notify>,
    ) -> Result<Pending<Result<Vec<LoadedReflection>, PaperHostError>>, PaperHostError> {
        let position = self
            .snapshot()
            .positions
            .iter()
            .find(|position| {
                position.account_id == account && position.instrument.key == instrument_key
            })
            .ok_or(PaperHostError::TradeNotFound)?;
        let anchors = position
            .entry_order_ids
            .iter()
            .flatten()
            .copied()
            .map(TradeJournalAnchor::Order)
            .collect();
        Ok(self.load_reflections(account, anchors, notify))
    }

    fn load_reflections(
        &self,
        account: u64,
        anchors: Vec<TradeJournalAnchor>,
        notify: Option<Notify>,
    ) -> Pending<Result<Vec<LoadedReflection>, PaperHostError>> {
        let store = self.store.clone();
        work_queue::start(notify, move || {
            let rows = {
                let store = store.lock().map_err(|_| PaperHostError::StoreUnavailable)?;
                let mut rows = Vec::new();
                for anchor in anchors {
                    if let Some(entry) = store
                        .paper_trade_reflection(account, anchor)
                        .map_err(|error| PaperHostError::Load(error.to_string()))?
                    {
                        let image = if entry.image_captured_at.is_some() {
                            store
                                .paper_trade_image(account, anchor)
                                .map_err(|error| PaperHostError::Load(error.to_string()))?
                        } else {
                            None
                        };
                        rows.push((entry, image));
                    }
                }
                rows
            };
            Ok(rows
                .into_iter()
                .map(|(entry, png)| {
                    let image = match (entry.image_captured_at, png) {
                        (None, _) => JournalImage::None,
                        (Some(_), None) => JournalImage::Missing,
                        (Some(_), Some(png)) => match decode_trade_png(&png) {
                            Ok(image) => JournalImage::Ready(image),
                            Err(_) => JournalImage::Corrupt,
                        },
                    };
                    LoadedReflection { entry, image }
                })
                .collect())
        })
    }
}
