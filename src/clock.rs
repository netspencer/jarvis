use chrono::{DateTime, Duration, Utc};
use std::sync::RwLock;

/// Abstraction over wall-clock time so expiry, rate limits, and scheduled jobs
/// can be tested deterministically with `FakeClock`.
pub trait Clock: Send + Sync + std::fmt::Debug {
    fn now_utc(&self) -> DateTime<Utc>;
}

/// Real system UTC clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_utc(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Deterministic controllable clock for automated tests.
#[derive(Debug)]
pub struct FakeClock {
    now: RwLock<DateTime<Utc>>,
}

impl FakeClock {
    pub fn new(initial: DateTime<Utc>) -> Self {
        Self {
            now: RwLock::new(initial),
        }
    }

    pub fn advance(&self, delta: Duration) {
        let mut guard = self.now.write().expect("FakeClock lock poisoned");
        *guard += delta;
    }

    pub fn set(&self, instant: DateTime<Utc>) {
        let mut guard = self.now.write().expect("FakeClock lock poisoned");
        *guard = instant;
    }
}

impl Clock for FakeClock {
    fn now_utc(&self) -> DateTime<Utc> {
        *self.now.read().expect("FakeClock lock poisoned")
    }
}
