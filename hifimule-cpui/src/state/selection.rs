//! Rows checked in a list, for an action on all of them.

use std::collections::HashSet;

use super::library::Item;

#[derive(Debug, Default)]
pub struct Selection {
    ids: HashSet<String>,
    /// Where a range starts: the row last checked by itself.
    anchor: Option<usize>,
}

impl Selection {
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn has(&self, basket_id: &str) -> bool {
        self.ids.contains(basket_id)
    }

    /// Checks or unchecks a row, if it has a checkbox at all.
    pub fn toggle(&mut self, row: usize, items: &[Item]) {
        let Some(item) = items.get(row).filter(|item| item.selectable()) else {
            return;
        };
        if !self.ids.remove(item.basket_id()) {
            self.ids.insert(item.basket_id().to_owned());
        }
        self.anchor = Some(row);
    }

    /// Checks everything from the row last checked to this one; false if there is none.
    pub fn extend(&mut self, row: usize, items: &[Item]) -> bool {
        let Some(anchor) = self.anchor else {
            return false;
        };
        let (from, to) = (anchor.min(row), anchor.max(row));
        let range = items.iter().take(to + 1).skip(from);
        let range = range.filter(|item| item.selectable());
        self.ids
            .extend(range.map(|item| item.basket_id().to_owned()));
        true
    }

    pub fn clear(&mut self) {
        *self = Selection::default();
    }

    /// The checked items, in the order they are listed.
    pub fn of<'a>(&'a self, items: &'a [Item]) -> impl Iterator<Item = &'a Item> {
        items.iter().filter(|item| self.has(item.basket_id()))
    }
}
