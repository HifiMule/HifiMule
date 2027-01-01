//! Carries results from worker threads to the UI thread and wakes it.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};

use cpui::Waker;

pub struct Mailbox<T> {
    sender: Sender<T>,
    waker: Arc<OnceLock<Waker>>,
}

impl<T> Clone for Mailbox<T> {
    fn clone(&self) -> Self {
        Mailbox {
            sender: self.sender.clone(),
            waker: self.waker.clone(),
        }
    }
}

impl<T> Mailbox<T> {
    pub fn new() -> (Mailbox<T>, Receiver<T>) {
        let (sender, receiver) = channel();
        let waker = Arc::new(OnceLock::new());
        (Mailbox { sender, waker }, receiver)
    }

    /// Messages sent before this wait in the channel; the first update reads them.
    pub fn attach(&self, waker: Waker) {
        let _ = self.waker.set(waker);
    }

    /// False once the UI is gone, so that a worker can stop.
    pub fn send(&self, message: T) -> bool {
        let sent = self.sender.send(message).is_ok();
        if let Some(waker) = self.waker.get() {
            waker.wake();
        }
        sent
    }
}
