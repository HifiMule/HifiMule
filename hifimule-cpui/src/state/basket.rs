//! What is chosen for syncing, in the order it was added.

use serde::Deserialize;

use super::library::Item;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasketItem {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub server_id: Option<String>,
    #[serde(default)]
    pub child_count: u32,
    /// Zero while unknown.
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(skip)]
    pub cover: Option<String>,
}

#[derive(Debug, Default)]
pub struct Basket {
    items: Vec<BasketItem>,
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
        if self.has(&item.id) {
            return self.remove(&item.id);
        }
        self.items.push(BasketItem {
            id: item.id.clone(),
            name: item.name.clone(),
            kind: item.kind.to_owned(),
            server_id: item.server_id.clone(),
            child_count: item.count,
            size_bytes: 0,
            cover: item.cover.clone(),
        });
    }

    pub fn remove(&mut self, id: &str) {
        self.items.retain(|item| item.id != id);
    }

    /// Replaces everything with a device's saved basket.
    pub fn hydrate(&mut self, items: serde_json::Value) -> Result<(), String> {
        let mut items: Vec<BasketItem> =
            serde_json::from_value(items).map_err(|error| error.to_string())?;
        for item in &mut items {
            item.cover = Some(item.id.clone());
        }
        self.items = items;
        Ok(())
    }

    /// The number of tracks, or `None` while an artist's is unknown: until its size is looked up,
    /// its count is of albums.
    pub fn tracks(&self) -> Option<u32> {
        let counts = self.items.iter().map(|item| {
            let of_albums = item.kind == "MusicArtist" && item.size_bytes == 0;
            (!of_albums).then_some(item.child_count)
        });
        counts.sum()
    }

    /// The total size, or `None` while the size of any item is unknown.
    pub fn size(&self) -> Option<u64> {
        let sizes = self.items.iter().map(|item| item.size_bytes);
        sizes.map(|size| (size > 0).then_some(size)).sum()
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
            subtitle: None,
            year: None,
            count,
            cover: Some("cover".into()),
        }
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
        assert_eq!((basket.tracks(), basket.size()), (Some(7), Some(3 << 20)));
        // Artwork is looked up by the item itself, as nothing else was saved.
        assert_eq!(basket.items()[0].cover.as_deref(), Some("x"));
    }

    #[test]
    fn a_malformed_basket_changes_nothing() {
        let mut basket = Basket::default();
        basket.toggle(&item("a", 3));
        assert!(basket.hydrate(json!([{"name": "no id"}])).is_err());
        assert!(basket.has("a"));
    }

    #[test]
    fn an_unknown_size_is_not_shown_as_zero() {
        let mut basket = Basket::default();
        assert_eq!(basket.size(), Some(0));
        basket.toggle(&item("a", 3));
        assert_eq!(basket.size(), None);
    }

    #[test]
    fn sizes_read_as_in_the_current_ui() {
        assert_eq!(format_size(0), "0 MB");
        assert_eq!(format_size(150 << 20), "150 MB");
        assert_eq!(format_size(3 << 29), "1.5 GB");
    }
}
