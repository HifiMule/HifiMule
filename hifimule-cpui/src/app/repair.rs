//! Repairing what is recorded of a device after a sync that was interrupted.

use serde_json::json;

use super::receive::malformed;
use super::{HifiMule, Message};
use crate::client::RpcError;
use crate::state::repair::{Found, Repair};
use crate::text::describe_error;

pub enum RepairNews {
    Found(Result<Found, RpcError>),
    Pruned(Result<(), RpcError>),
    Linked(Result<(), RpcError>),
    Cleared(Result<(), RpcError>),
}

impl HifiMule {
    pub fn repair(&self) -> Option<&Repair> {
        self.repair.as_ref()
    }

    /// Looks for what differs, in a dialog of its own.
    pub(super) fn open_repair(&mut self) {
        if self.repair.as_ref().is_some_and(|repair| repair.busy) {
            return;
        }
        self.repair_turn += 1;
        self.repair = Some(Repair::default());
        self.repair_device = self.desk.devices.device_id().map(str::to_owned);
        self.find_differences();
    }

    pub(super) fn close_repair(&mut self) {
        if self.repair.as_ref().is_some_and(|repair| !repair.busy) {
            self.repair = None;
        }
    }

    /// Closes when the device it is about is no longer the one chosen.
    pub(super) fn leave_repair(&mut self) {
        let device = self.desk.devices.device_id();
        if self.repair.is_none() || device == self.repair_device.as_deref() {
            return;
        }
        let replaced = device.is_some();
        self.repair = None;
        self.repair_turn += 1;
        if replaced {
            self.complain(self.text.get("basket.device_changed"));
        }
    }

    fn find_differences(&self) {
        let turn = self.repair_turn;
        let only = self.only(self.repair_device.clone());
        self.spawn(move |daemon| {
            let found = only.call(daemon, "manifest_get_discrepancies", json!({}));
            let found = found.and_then(|found| {
                serde_json::from_value(found).map_err(|error| malformed(error.to_string()))
            });
            Message::Repair(turn, RepairNews::Found(found))
        });
    }

    /// Whether something can be changed now. If so, that counts as begun.
    fn mend(&mut self) -> bool {
        let repair = self.repair.as_mut().filter(|repair| !repair.busy);
        repair.map(|repair| repair.busy = true).is_some()
    }

    pub(super) fn prune(&mut self, ids: Vec<String>) {
        if ids.is_empty() || !self.mend() {
            return;
        }
        let turn = self.repair_turn;
        let only = self.only(self.repair_device.clone());
        self.spawn(move |daemon| {
            let answer = only.call(daemon, "manifest_prune", json!({ "itemIds": ids }));
            Message::Repair(turn, RepairNews::Pruned(answer.map(|_| ())))
        });
    }

    pub(super) fn link(&mut self, path: String) {
        let repair = self.repair.as_mut();
        if let Some(id) = repair.and_then(|repair| repair.link(&path)) {
            self.link_to(id, path);
        }
    }

    pub(super) fn link_to(&mut self, id: String, path: String) {
        if !self.mend() {
            return;
        }
        let turn = self.repair_turn;
        let only = self.only(self.repair_device.clone());
        self.spawn(move |daemon| {
            let params = json!({ "jellyfinId": id, "newLocalPath": path });
            let answer = only.call(daemon, "manifest_relink", params);
            let answer = answer.and_then(|answer| match answer["success"].as_bool() {
                Some(false) => Err(malformed(path)),
                _ => Ok(()),
            });
            Message::Repair(turn, RepairNews::Linked(answer))
        });
    }

    pub(super) fn clear_dirty(&mut self) {
        if !self.mend() {
            return;
        }
        let turn = self.repair_turn;
        let only = self.only(self.repair_device.clone());
        self.spawn(move |daemon| {
            let answer = only.call(daemon, "manifest_clear_dirty", json!({}));
            Message::Repair(turn, RepairNews::Cleared(answer.map(|_| ())))
        });
    }

    pub(super) fn repair_news(&mut self, turn: u64, news: RepairNews) {
        if self.repair_turn != turn {
            return;
        }
        let Some(repair) = &mut self.repair else {
            return;
        };
        let (key, answer) = match news {
            RepairNews::Found(found) => {
                let text = &self.text;
                return repair.looked(found.map_err(|error| describe_error(&error, text)));
            }
            RepairNews::Pruned(answer) => ("repair.prune_failed", answer),
            RepairNews::Linked(answer) => ("repair.relink_failed", answer),
            RepairNews::Cleared(Ok(())) => {
                self.repair = None;
                self.desk.devices.dirty = false;
                return self.desk.refresh();
            }
            RepairNews::Cleared(answer) => ("repair.clear_dirty_failed", answer),
        };
        match answer {
            Ok(()) => self.find_differences(),
            Err(error) => {
                repair.busy = false;
                let error = describe_error(&error, &self.text);
                self.complain(self.text.with(key, &[("message", &error)]));
            }
        }
    }
}
