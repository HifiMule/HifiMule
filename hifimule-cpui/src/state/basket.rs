//! What is chosen for syncing, in the order it was added.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::estimate::ItemEstimate;
use super::library::Item;
use super::servers::Server;

/// Versions up to 0.23 put auto-fill among the items; these ids are never saved.
const FILL_SLOT: &str = "__auto_fill_slot__";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasketItem {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default)]
    pub child_count: u32,
    /// How long it plays, in ten millionths of a second.
    #[serde(default)]
    pub size_ticks: i64,
    /// Zero while unknown.
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(skip)]
    pub cover: Option<String>,
}

impl BasketItem {
    /// Whether it is on another server than the one browsed, where it cannot be changed.
    pub fn locked(&self, server: Option<&str>) -> bool {
        let own = self.server_id.as_deref().zip(server);
        own.is_some_and(|(own, server)| own != server)
    }

    /// The number of tracks, or `None` while an artist's is unknown: until its size is looked up,
    /// its count is of albums.
    pub fn tracks(&self) -> Option<u32> {
        let of_albums = self.kind == "MusicArtist" && self.size_bytes == 0;
        (!of_albums).then_some(self.child_count)
    }
}

#[derive(Debug, Default)]
pub struct Basket {
    items: Vec<BasketItem>,
    /// It differs from what was last synced.
    pub proposed: bool,
}

impl Basket {
    pub fn items(&self) -> &[BasketItem] {
        &self.items
    }

    pub fn has(&self, id: &str) -> bool {
        self.items.iter().any(|item| item.id == id)
    }

    /// Adds the item, or removes it if it is there.
    pub fn toggle(&mut self, item: &Item) {
        if self.has(item.basket_id()) {
            self.remove(item.basket_id());
        } else {
            self.add(item);
        }
    }

    /// Adds the item; false if it is there already.
    pub fn add(&mut self, item: &Item) -> bool {
        if self.has(item.basket_id()) {
            return false;
        }
        self.items.push(BasketItem {
            id: item.basket_id().to_owned(),
            name: item.name.clone(),
            kind: item.basket_kind().to_owned(),
            server_id: item.server_id.clone(),
            artist: None,
            child_count: item.count,
            size_ticks: item.ticks,
            size_bytes: item.size,
            cover: item.cover.clone(),
        });
        self.proposed = true;
        true
    }

    /// Removes what is on a server, and says how much that was.
    pub fn remove_from(&mut self, server: &Server) -> usize {
        let before = self.items.len();
        let own = |item: &BasketItem| item.server_id.as_deref().is_some_and(|id| server.owns(id));
        self.items.retain(|item| !own(item));
        let removed = before - self.items.len();
        self.proposed |= removed > 0;
        removed
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.proposed = true;
    }

    pub fn remove(&mut self, id: &str) {
        self.items.retain(|item| item.id != id);
        self.proposed = true;
    }

    /// The device is gone, and what was chosen for it with it.
    pub fn forget(&mut self) {
        *self = Basket::default();
    }

    /// Replaces everything with a device's saved basket.
    pub fn hydrate(&mut self, items: Value) -> Result<(), String> {
        let mut items: Vec<BasketItem> =
            serde_json::from_value(items).map_err(|error| error.to_string())?;
        items.retain(|item| {
            let rest = item.id.strip_prefix(FILL_SLOT);
            !rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
        });
        for item in &mut items {
            item.cover = Some(item.id.clone());
        }
        self.items = items;
        self.proposed = false;
        Ok(())
    }

    /// Takes over what the daemon measured. That is no change of what is chosen.
    pub fn measure(&mut self, estimates: &[ItemEstimate], server: Option<&str>) {
        for item in &mut self.items {
            let own = item.server_id.as_deref().or(server);
            let mut estimates = estimates.iter();
            let found =
                estimates.find(|found| found.id == item.id && found.server_id.as_deref() == own);
            if let Some(found) = found {
                item.child_count = found.child_count;
                item.size_ticks = found.size_ticks;
                item.size_bytes = found.size_bytes;
            }
        }
    }

    /// The ids of what is on this server.
    pub fn ids_on(&self, server: &str) -> Vec<&str> {
        let own = |item: &&BasketItem| item.server_id.as_deref() == Some(server);
        self.items
            .iter()
            .filter(own)
            .map(|item| &*item.id)
            .collect()
    }

    /// Whether what is chosen now is what was chosen then.
    pub fn is_same(&self, ids: &BTreeSet<String>) -> bool {
        self.items.len() == ids.len() && self.items.iter().all(|item| ids.contains(&item.id))
    }

    pub fn ids(&self) -> BTreeSet<String> {
        self.items.iter().map(|item| item.id.clone()).collect()
    }

    /// The number of tracks, or `None` while that of any item is unknown.
    pub fn tracks(&self) -> Option<u32> {
        self.items.iter().map(BasketItem::tracks).sum()
    }
}

pub fn format_size(bytes: u64) -> String {
    let bytes = bytes as f64;
    let (mega, giga) = (f64::from(1 << 20), f64::from(1 << 30));
    if bytes >= giga {
        format!("{:.1} GB", bytes / giga)
    } else {
        format!("{:.0} MB", bytes / mega)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(id: &str, count: u32) -> Item {
        Item {
            id: id.into(),
            server_id: Some("s".into()),
            name: id.to_uppercase(),
            kind: "MusicAlbum",
            count,
            cover: Some("cover".into()),
            ..Item::default()
        }
    }

    fn bytes(basket: &Basket) -> u64 {
        basket.items.iter().map(|item| item.size_bytes).sum()
    }

    #[test]
    fn toggling_adds_in_order_then_removes() {
        let mut basket = Basket::default();
        basket.toggle(&item("a", 3));
        basket.toggle(&item("b", 4));
        assert!(basket.has("a") && basket.has("b"));
        assert_eq!(basket.tracks(), Some(7));
        assert_eq!(basket.items()[0].cover.as_deref(), Some("cover"));
        basket.toggle(&item("a", 3));
        assert!(!basket.has("a"));
        assert_eq!(basket.items().len(), 1);
        basket.remove("b");
        assert!(basket.items().is_empty());
    }

    #[test]
    fn favorites_are_added_as_what_they_stand_for() {
        let mut basket = Basket::default();
        let favorite = Item {
            basket: Some(("favorites:album:a".into(), "FavoriteAlbum")),
            size: 7,
            ..item("a", 1)
        };
        assert!(basket.add(&favorite) && !basket.add(&favorite));
        let added = &basket.items()[0];
        assert_eq!(
            (&*added.id, &*added.kind),
            ("favorites:album:a", "FavoriteAlbum")
        );
        assert!(
            basket.add(&item("a", 3)),
            "the album itself is something else"
        );
        basket.toggle(&favorite);
    }

    #[test]
    fn a_removed_server_takes_its_items_with_it() {
        let server = |id: &str, portable: &str| -> Server {
            serde_json::from_value(json!({"id": id, "serverId": portable, "url": "", "serverType": "", "username": ""}))
                .unwrap()
        };
        let mut basket = Basket::default();
        basket.add(&item("a", 1));
        let old = Item {
            server_id: Some("local".into()),
            ..item("b", 1)
        };
        basket.add(&old);
        basket.add(&Item {
            server_id: Some("other".into()),
            ..item("c", 1)
        });
        assert_eq!(basket.remove_from(&server("local", "s")), 2);
        assert_eq!(basket.items().len(), 1);
        basket.proposed = false;
        assert_eq!(basket.remove_from(&server("local", "s")), 0);
        assert!(!basket.proposed, "nothing was removed");
    }

    #[test]
    fn a_saved_basket_replaces_the_current_one() {
        let mut basket = Basket::default();
        basket.toggle(&item("a", 3));
        let saved = json!([
            {"id": "x", "name": "X", "type": "MusicAlbum", "serverId": "s",
             "childCount": 2, "sizeTicks": 0, "sizeBytes": 1048576},
            {"id": "y", "name": "Y", "type": "Playlist", "childCount": 5, "sizeBytes": 2097152}
        ]);
        basket.hydrate(saved).unwrap();
        assert!(!basket.has("a"));
        assert_eq!((basket.tracks(), bytes(&basket)), (Some(7), 3 << 20));
        // Artwork is looked up by the item itself, as nothing else was saved.
        assert_eq!(basket.items()[0].cover.as_deref(), Some("x"));
    }

    #[test]
    fn what_the_user_changes_is_proposed_for_syncing() {
        let mut basket = Basket::default();
        let changes: [fn(&mut Basket); 3] = [
            |basket| basket.toggle(&item("a", 1)),
            |basket| basket.remove("a"),
            |basket| basket.clear(),
        ];
        for change in changes {
            basket.proposed = false;
            change(&mut basket);
            assert!(basket.proposed);
        }
        basket.hydrate(json!([])).unwrap();
        assert!(!basket.proposed, "it is what the device has");
    }

    #[test]
    fn auto_fill_is_not_an_item() {
        let mut basket = Basket::default();
        let saved = |id: &str| json!({"id": id, "name": "x", "type": "AutoFillSlot"});
        let saved = json!([
            saved("__auto_fill_slot__"),
            saved("__auto_fill_slot__:s"),
            saved("__auto_fill_slot__2"),
        ]);
        basket.hydrate(saved).unwrap();
        assert_eq!(basket.ids(), ["__auto_fill_slot__2".to_owned()].into());
    }

    #[test]
    fn an_item_is_sent_as_the_daemon_wants_it() {
        let mut basket = Basket::default();
        basket.add(&item("a", 3));
        assert_eq!(
            serde_json::to_value(basket.items()).unwrap(),
            json!([{"id": "a", "name": "A", "type": "MusicAlbum", "serverId": "s",
                    "childCount": 3, "sizeTicks": 0, "sizeBytes": 0}])
        );
    }

    #[test]
    fn what_was_measured_changes_no_choice() {
        let mut basket = Basket::default();
        basket.add(&item("a", 1));
        basket.proposed = false;
        let measured = |server: &str| -> ItemEstimate {
            serde_json::from_value(json!({"id": "a", "serverId": server, "childCount": 12,
                "sizeTicks": 5, "sizeBytes": 700, "plannedBytes": 1}))
            .unwrap()
        };
        basket.measure(&[measured("other")], Some("s"));
        basket.measure(&[measured("s")], None);
        assert_eq!((basket.tracks(), bytes(&basket)), (Some(12), 700));
        assert!(!basket.proposed);
    }

    #[test]
    fn items_of_another_server_are_locked() {
        let mut basket = Basket::default();
        basket.add(&item("a", 1));
        let item = &basket.items()[0];
        assert!(item.locked(Some("other")));
        assert!(!item.locked(Some("s")) && !item.locked(None));
        assert!(!BasketItem::default().locked(Some("s")));
        assert_eq!(
            (basket.ids_on("s"), basket.ids_on("other")),
            (vec!["a"], vec![])
        );
    }

    #[test]
    fn a_malformed_basket_changes_nothing() {
        let mut basket = Basket::default();
        basket.toggle(&item("a", 3));
        assert!(basket.hydrate(json!([{"name": "no id"}])).is_err());
        assert!(basket.has("a"));
    }

    #[test]
    fn sizes_read_as_in_the_current_ui() {
        assert_eq!(format_size(0), "0 MB");
        assert_eq!(format_size(150 << 20), "150 MB");
        assert_eq!(format_size(3 << 29), "1.5 GB");
    }
}
