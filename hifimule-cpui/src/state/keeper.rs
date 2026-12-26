//! Saves the basket to its device, a moment after the last change and one save at a time.
//!
//! A copy on this computer keeps what did not reach the device: the window can be closed, or the
//! device unplugged, before the save.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::basket::{Basket, BasketItem};
use crate::client::RpcError;

pub const SAVE_AFTER: Duration = Duration::from_secs(1);
/// The daemon's code for a basket that something else changed.
const CONFLICT: i64 = -32009;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Copy {
    device_id: String,
    basket_hash: String,
    /// The device does not have this yet.
    unsaved: bool,
    proposed: bool,
    basket_items: Vec<BasketItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    device: String,
    /// Of the basket the device holds.
    hash: String,
}

/// How a save ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Done,
    Failed,
    /// What the device has now must be read again.
    Conflict,
    /// It was for a device that is no longer the one chosen.
    Late,
}

#[derive(Debug, Default)]
pub struct Keeper {
    target: Option<Target>,
    /// Counts the devices, to tell a late answer.
    turn: u64,
    due: Option<Instant>,
    busy: bool,
    unsaved: bool,
    /// What was sent last.
    sent: Vec<String>,
    /// What the daemon was given and could not write. It may go by it all the same.
    failed: Option<Vec<String>>,
}

/// What was chosen here when the device turned out to hold something else.
#[derive(Debug)]
pub struct Rescue {
    device: String,
    failed: Option<Vec<String>>,
    items: Vec<BasketItem>,
}

fn ids(items: &[BasketItem]) -> Vec<String> {
    items.iter().map(|item| item.id.clone()).collect()
}

impl Keeper {
    /// The device whose basket is shown.
    pub fn device(&self) -> Option<&str> {
        self.target.as_ref().map(|target| &*target.device)
    }

    pub fn forget(&mut self) {
        *self = Keeper {
            turn: self.turn + 1,
            ..Keeper::default()
        };
    }

    /// Shows the basket of a device, `answer` being what the daemon says it holds and `copy` what
    /// was kept here. Changes that did not reach that very basket are taken up again.
    pub fn open(
        &mut self,
        basket: &mut Basket,
        device: &str,
        mut answer: Value,
        copy: Option<Value>,
        now: Instant,
    ) -> Result<(), String> {
        if answer["targetDeviceId"] != device {
            return Err("the basket is of another device".into());
        }
        let hash = answer["basketHash"].as_str().unwrap_or_default().to_owned();
        basket.hydrate(answer["basketItems"].take())?;
        self.forget();
        let copy = copy.and_then(|copy| serde_json::from_value::<Copy>(copy).ok());
        let copy = copy.filter(|copy| copy.device_id == device && copy.basket_hash == hash);
        if let Some(copy) = copy {
            if copy.unsaved {
                let items = serde_json::to_value(copy.basket_items);
                basket.hydrate(items.map_err(|error| error.to_string())?)?;
                self.unsaved = true;
                self.due = Some(now);
            }
            basket.proposed = copy.proposed;
        }
        let device = device.to_owned();
        self.target = Some(Target { device, hash });
        Ok(())
    }

    /// What to give to `take_up` once the basket was read again.
    pub fn rescue(&self, basket: &Basket) -> Option<Rescue> {
        Some(Rescue {
            device: self.device()?.to_owned(),
            failed: self.failed.clone(),
            items: basket.items().to_vec(),
        })
    }

    /// Goes on with what was chosen here if what the device holds came from here too: a save that
    /// failed on the device alone. Returns false if the choice is lost to a change made elsewhere.
    pub fn take_up(&mut self, basket: &mut Basket, rescue: Rescue, now: Instant) -> bool {
        let held = ids(basket.items());
        if self.device() != Some(&*rescue.device) || held == ids(&rescue.items) {
            return true;
        }
        if rescue.failed != Some(held) {
            return false;
        }
        let items = serde_json::to_value(rescue.items);
        let taken = items.is_ok_and(|items| basket.hydrate(items).is_ok());
        if taken {
            basket.proposed = true;
            self.changed(now);
        }
        taken
    }

    /// The basket was changed here.
    pub fn changed(&mut self, now: Instant) {
        if self.target.is_some() {
            self.unsaved = true;
            self.due = Some(now + SAVE_AFTER);
        }
    }

    /// Before the device changes: saves now what is not saved.
    pub fn hurry(&mut self, now: Instant) {
        if self.unsaved && !self.busy {
            self.due = Some(now);
        }
    }

    /// Whether everything reached the device.
    pub fn is_settled(&self) -> bool {
        !self.unsaved && !self.busy
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// When to call `next` again.
    pub fn due(&self) -> Option<Instant> {
        self.due.filter(|_| !self.busy)
    }

    /// What to save now, if anything, with the number to give back to `saved`.
    pub fn next(&mut self, basket: &Basket, now: Instant) -> Option<(u64, Value)> {
        let target = self.target.as_ref()?;
        self.due().filter(|due| *due <= now)?;
        self.due = None;
        self.busy = true;
        self.unsaved = false;
        self.sent = ids(basket.items());
        let params = json!({
            "basketItems": basket.items(),
            "targetDeviceId": target.device,
            "expectedBasketHash": target.hash,
        });
        Some((self.turn, params))
    }

    pub fn saved(&mut self, turn: u64, answer: Result<Value, RpcError>) -> Saved {
        if self.turn != turn {
            return Saved::Late;
        }
        self.busy = false;
        match answer {
            Ok(answer) => {
                self.failed = None;
                if let (Some(target), Some(hash)) =
                    (&mut self.target, answer["basketHash"].as_str())
                {
                    hash.clone_into(&mut target.hash);
                }
                Saved::Done
            }
            Err(error) if error.code == json!(CONFLICT) => {
                self.unsaved = true;
                Saved::Conflict
            }
            Err(_) => {
                self.failed = Some(std::mem::take(&mut self.sent));
                // Kept here, and tried again with the next change.
                self.unsaved = true;
                Saved::Failed
            }
        }
    }

    /// What to keep on this computer.
    pub fn copy(&self, basket: &Basket) -> Option<Value> {
        let target = self.target.as_ref()?;
        let copy = Copy {
            device_id: target.device.clone(),
            basket_hash: target.hash.clone(),
            unsaved: !self.is_settled(),
            proposed: basket.proposed,
            basket_items: basket.items().to_vec(),
        };
        serde_json::to_value(copy).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::library::Item;

    fn album(id: &str) -> Item {
        Item {
            id: id.into(),
            kind: "MusicAlbum",
            ..Item::default()
        }
    }

    fn on_device(hash: &str, ids: &[&str]) -> Value {
        let items = ids
            .iter()
            .map(|id| json!({"id": id, "name": id, "type": "MusicAlbum"}));
        json!({ "targetDeviceId": "dev", "basketHash": hash, "basketItems": items.collect::<Vec<_>>() })
    }

    fn opened(copy: Option<Value>, now: Instant) -> (Keeper, Basket) {
        let (mut keeper, mut basket) = (Keeper::default(), Basket::default());
        let answer = on_device("h1", &["a"]);
        keeper.open(&mut basket, "dev", answer, copy, now).unwrap();
        (keeper, basket)
    }

    fn failure(code: i64) -> RpcError {
        RpcError {
            code: code.into(),
            message: "no".into(),
            data: Value::Null,
        }
    }

    #[test]
    fn changes_are_saved_together_a_moment_after_the_last() {
        let now = Instant::now();
        let (mut keeper, mut basket) = opened(None, now);
        assert!(keeper.is_settled());
        basket.add(&album("b"));
        keeper.changed(now);
        let later = now + Duration::from_millis(900);
        basket.add(&album("c"));
        keeper.changed(later);
        assert!(
            keeper.next(&basket, now + SAVE_AFTER).is_none(),
            "still changing"
        );
        let (turn, params) = keeper.next(&basket, later + SAVE_AFTER).unwrap();
        assert_eq!(params["basketItems"].as_array().unwrap().len(), 3);
        assert_eq!(
            (&params["targetDeviceId"], &params["expectedBasketHash"]),
            (&json!("dev"), &json!("h1"))
        );
        assert!(!keeper.is_settled(), "the answer is still to come");
        assert_eq!(
            keeper.saved(turn, Ok(json!({"basketHash": "h2"}))),
            Saved::Done
        );
        assert!(keeper.is_settled());
    }

    #[test]
    fn a_change_during_a_save_is_saved_after_it_and_on_top_of_it() {
        let now = Instant::now();
        let (mut keeper, basket) = opened(None, now);
        keeper.changed(now);
        let (turn, _) = keeper.next(&basket, now + SAVE_AFTER).unwrap();
        keeper.changed(now + SAVE_AFTER);
        let after = now + 3 * SAVE_AFTER;
        assert!(keeper.next(&basket, after).is_none(), "one at a time");
        keeper.saved(turn, Ok(json!({"basketHash": "h2"})));
        assert!(!keeper.is_settled());
        let (_, params) = keeper.next(&basket, after).unwrap();
        assert_eq!(params["expectedBasketHash"], "h2");
    }

    #[test]
    fn a_failed_save_is_tried_again_before_the_device_changes() {
        let now = Instant::now();
        let (mut keeper, basket) = opened(None, now);
        keeper.changed(now);
        let (turn, _) = keeper.next(&basket, now + SAVE_AFTER).unwrap();
        assert_eq!(keeper.saved(turn, Err(failure(-32010))), Saved::Failed);
        assert_eq!(keeper.due(), None);
        assert!(!keeper.is_settled());
        keeper.hurry(now);
        assert!(keeper.next(&basket, now).is_some());
    }

    #[test]
    fn a_save_for_another_device_says_nothing_about_this_one() {
        let now = Instant::now();
        let (mut keeper, mut basket) = opened(None, now);
        keeper.changed(now);
        let (turn, _) = keeper.next(&basket, now + SAVE_AFTER).unwrap();
        let answer = json!({"targetDeviceId": "two", "basketHash": "other", "basketItems": []});
        keeper.open(&mut basket, "two", answer, None, now).unwrap();
        assert_eq!(
            keeper.saved(turn, Ok(json!({"basketHash": "h9"}))),
            Saved::Late
        );
        assert_eq!(keeper.copy(&basket).unwrap()["basketHash"], "other");
    }

    #[test]
    fn a_basket_changed_elsewhere_is_read_again() {
        let now = Instant::now();
        let (mut keeper, basket) = opened(None, now);
        keeper.changed(now);
        let (turn, _) = keeper.next(&basket, now + SAVE_AFTER).unwrap();
        assert_eq!(keeper.saved(turn, Err(failure(CONFLICT))), Saved::Conflict);
        assert_eq!(keeper.copy(&basket).unwrap()["unsaved"], true);
    }

    #[test]
    fn what_did_not_reach_the_device_is_taken_up_again() {
        let now = Instant::now();
        let (mut keeper, mut basket) = opened(None, now);
        basket.add(&album("b"));
        keeper.changed(now);
        let copy = keeper.copy(&basket);
        let (mut again, basket) = opened(copy.clone(), now);
        assert!(basket.has("a") && basket.has("b") && basket.proposed);
        assert!(again.next(&basket, now).is_some(), "saved at once");
        // Unless the device has moved on.
        let (mut keeper, mut basket) = (Keeper::default(), Basket::default());
        keeper
            .open(&mut basket, "dev", on_device("h7", &["z"]), copy, now)
            .unwrap();
        assert!(basket.has("z") && !basket.has("b") && !basket.proposed);
        assert!(keeper.is_settled());
    }

    #[test]
    fn a_change_not_synced_yet_is_still_proposed_the_next_time() {
        let now = Instant::now();
        let (keeper, mut basket) = opened(None, now);
        basket.proposed = true;
        let copy = keeper.copy(&basket);
        let (keeper, basket) = opened(copy, now);
        assert!(basket.proposed && keeper.is_settled());
        let (_, basket) = opened(Some(json!({"nonsense": 1})), now);
        assert!(!basket.proposed);
    }

    #[test]
    fn the_basket_of_another_device_is_refused() {
        let (mut keeper, mut basket) = (Keeper::default(), Basket::default());
        let answer = on_device("h1", &["a"]);
        assert!(
            keeper
                .open(&mut basket, "two", answer, None, Instant::now())
                .is_err()
        );
        assert_eq!(keeper.device(), None);
        assert!(basket.items().is_empty());
    }

    #[test]
    fn a_basket_of_no_device_is_refused() {
        let (mut keeper, mut basket) = (Keeper::default(), Basket::default());
        let answer = json!({"targetDeviceId": null, "basketHash": null, "basketItems": []});
        let opened = keeper.open(&mut basket, "dev", answer, None, Instant::now());
        assert!(opened.is_err() && keeper.device().is_none());
    }

    #[test]
    fn without_a_device_nothing_is_saved() {
        let mut keeper = Keeper::default();
        keeper.changed(Instant::now());
        assert_eq!(
            (keeper.due(), keeper.copy(&Basket::default())),
            (None, None)
        );
    }
}
