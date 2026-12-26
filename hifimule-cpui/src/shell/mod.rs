//! Everything around the window: the daemon's life cycle, single ownership and logging.

pub mod activation;
pub mod comfort;
pub mod launch;
pub mod log;
pub mod startup;
#[cfg(test)]
pub mod test_support;
pub mod tray_support;
