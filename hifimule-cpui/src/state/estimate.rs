//! The daemon's estimate of what a selection takes on the device, kept while it holds.

use std::time::{Duration, Instant};

use serde::Deserialize;

use super::basket::BasketItem;
use super::capacity::Size;

/// After a failure.
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Estimate {
    pub target_device_id: String,
    pub selected_bytes: u64,
    #[serde(default)]
    pub expected_bytes: Option<u64>,
    #[serde(default)]
    pub reserve_bytes: Option<u64>,
    #[serde(default)]
    pub items: Vec<ItemEstimate>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemEstimate {
    pub id: String,
    #[serde(default)]
    pub server_id: Option<String>,
    pub child_count: u32,
    pub size_ticks: i64,
    pub size_bytes: u64,
    pub planned_bytes: u64,
    #[serde(default)]
    pub expected_bytes: Option<u64>,
    #[serde(default)]
    pub reserve_bytes: Option<u64>,
}

impl Estimate {
    pub fn size(&self) -> Size {
        Size::new(self.selected_bytes, self.expected_bytes, self.reserve_bytes)
    }

    /// The size of another selection, as far as this one tells it: what was measured keeps its
    /// size, and the rest is sized coarsely until it is measured too.
    pub fn carried(&self, items: &[BasketItem], server: Option<&str>, kbps: Option<u64>) -> Size {
        let (mut measured, mut rest) = (Vec::new(), Vec::new());
        for item in items {
            match self.of(item, server) {
                Some(size) => measured.push(size),
                None => rest.push(item),
            }
        }
        // Tracks that are in several items count once in the whole.
        let measured = if !self.items.is_empty() && measured.len() == self.items.len() {
            self.size()
        } else {
            let none = Size::new(0, Some(0), Some(0));
            measured.into_iter().fold(none, Size::plus)
        };
        measured.plus(Size::planned(rest, kbps))
    }

    /// `server` is the one of items that name none.
    pub fn of(&self, item: &BasketItem, server: Option<&str>) -> Option<Size> {
        let server = item.server_id.as_deref().or(server);
        let mut items = self.items.iter();
        let found = items.find(|found| found.id == item.id && found.server_id.as_deref() == server);
        found.map(|found| {
            Size::new(
                found.planned_bytes,
                found.expected_bytes,
                found.reserve_bytes,
            )
        })
    }
}

/// The estimate of one selection, named by its key. What arrives for another is dropped.
#[derive(Debug, Default)]
pub struct Estimates {
    key: String,
    answer: Option<Estimate>,
    pending: bool,
    retry_at: Option<Instant>,
}

impl Estimates {
    pub fn get(&self, key: &str) -> Option<&Estimate> {
        self.answer.as_ref().filter(|_| self.key == key)
    }

    /// Whether to ask for this selection now. If so, that counts as asked.
    pub fn wants(&mut self, key: &str, now: Instant) -> bool {
        if self.key != key {
            *self = Estimates {
                key: key.to_owned(),
                ..Estimates::default()
            };
        }
        let due = self.retry_at.is_none_or(|at| at <= now);
        let wants = self.answer.is_none() && !self.pending && due;
        self.pending |= wants;
        wants
    }

    /// Takes what was asked for in another way.
    pub fn put(&mut self, key: String, answer: Estimate) {
        *self = Estimates {
            key,
            answer: Some(answer),
            ..Estimates::default()
        };
    }

    /// Returns true if the answer was waited for.
    pub fn apply(&mut self, key: &str, answer: Option<Estimate>, now: Instant) -> bool {
        if self.key != key || !self.pending {
            return false;
        }
        self.pending = false;
        self.retry_at = answer.is_none().then(|| now + RETRY_AFTER);
        self.answer = answer;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn estimate(bytes: u64) -> Estimate {
        serde_json::from_value(json!({
            "targetDeviceId": "dev", "selectedBytes": bytes, "expectedBytes": bytes - 1,
            "reserveBytes": 1, "trackCount": 2, "items": [
                {"id": "a", "serverId": "s", "childCount": 2, "sizeTicks": 3, "sizeBytes": 4,
                 "plannedBytes": bytes, "expectedBytes": bytes - 1, "reserveBytes": 1},
            ],
        }))
        .unwrap()
    }

    #[test]
    fn an_estimate_is_asked_for_once() {
        let (mut estimates, now) = (Estimates::default(), Instant::now());
        assert!(estimates.wants("one", now) && !estimates.wants("one", now));
        assert!(estimates.apply("one", Some(estimate(9)), now));
        assert_eq!(
            estimates.get("one").unwrap().size(),
            Size::new(9, Some(8), Some(1))
        );
        assert!(!estimates.wants("one", now));
        assert_eq!(estimates.get("two"), None);
        // Asked for by a sync, whatever is waited for here.
        assert!(estimates.wants("two", now));
        estimates.put("two".into(), estimate(5));
        assert_eq!(estimates.get("two"), Some(&estimate(5)));
        assert!(!estimates.apply("two", None, now));
    }

    #[test]
    fn an_answer_about_an_earlier_selection_is_dropped() {
        let (mut estimates, now) = (Estimates::default(), Instant::now());
        assert!(estimates.wants("one", now) && estimates.wants("two", now));
        assert!(!estimates.apply("one", Some(estimate(9)), now));
        assert!(!estimates.wants("two", now), "still waited for");
        assert!(estimates.apply("two", Some(estimate(5)), now));
    }

    #[test]
    fn after_a_failure_it_waits() {
        let (mut estimates, now) = (Estimates::default(), Instant::now());
        estimates.wants("one", now);
        estimates.apply("one", None, now);
        assert!(!estimates.wants("one", now + Duration::from_secs(29)));
        assert!(estimates.wants("one", now + Duration::from_secs(30)));
        assert!(
            estimates.apply("one", None, now) && estimates.wants("two", now),
            "for another, at once"
        );
    }

    #[test]
    fn what_was_measured_keeps_its_size_in_another_selection() {
        let item = |id: &str, bytes: u64| BasketItem {
            id: id.into(),
            server_id: Some("s".into()),
            size_bytes: bytes,
            ..BasketItem::default()
        };
        // Two items that share tracks: together they take less than the sum.
        let mut shared = estimate(9);
        shared.items.push(ItemEstimate {
            id: "b".into(),
            ..shared.items[0].clone()
        });
        let both = [item("a", 4), item("b", 4)];
        assert_eq!(shared.carried(&both, None, None), shared.size());
        let more = [item("a", 4), item("b", 4), item("new", 0)];
        assert_eq!(shared.carried(&more, None, Some(320)), shared.size());
        let known = [item("a", 4), item("b", 4), item("new", 6)];
        assert_eq!(shared.carried(&known, None, None).bytes, 15);
        assert_eq!(shared.carried(&both[..1], None, None).bytes, 9);
        assert_eq!(shared.carried(&[], None, None).bytes, 0);
    }

    #[test]
    fn an_item_is_found_by_its_server_too() {
        let item = |server: Option<&str>| BasketItem {
            id: "a".into(),
            server_id: server.map(str::to_owned),
            ..BasketItem::default()
        };
        let estimate = estimate(9);
        assert!(estimate.of(&item(Some("s")), None).is_some());
        assert!(estimate.of(&item(None), Some("s")).is_some());
        assert!(estimate.of(&item(Some("other")), Some("s")).is_none());
    }
}
