//! Per-provider-key in-flight request limits.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

#[derive(Clone, Default)]
pub struct Registry {
    gates: Arc<Mutex<HashMap<String, Gate>>>,
}

struct Gate {
    /// The latest configured limit for this key. Only the control-plane
    /// update (`set_limit`) changes it; a queued request with an older config
    /// snapshot must not lower it back while it waits.
    limit: usize,
    /// Requests currently holding a permit.
    in_flight: usize,
    /// Changed whenever a permit is released or the limit changes. Watch's
    /// version counter makes sure a waiter never misses that transition.
    changed: watch::Sender<u64>,
}

/// A permit for one in-flight request. Dropping it releases the slot.
pub struct Permit {
    gates: Arc<Mutex<HashMap<String, Gate>>>,
    key: String,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut gates = self.gates.lock().expect("concurrency registry lock");
        if let Some(gate) = gates.get_mut(&self.key) {
            gate.in_flight = gate.in_flight.saturating_sub(1);
            gate.changed.send_replace(gate.in_flight as u64);
        }
    }
}

impl Registry {
    /// Install the latest configured limit for this key. Zero and `None`
    /// both mean unlimited.
    ///
    /// Call this from the request path with the current configuration before
    /// [`Registry::acquire_stored`]. It is a separate operation so a request
    /// that has already been waiting cannot overwrite a newer setting with
    /// its own stale route snapshot.
    pub fn set_limit(&self, key: &str, limit: Option<usize>) {
        let limit = limit.unwrap_or(0);
        let mut gates = self.gates.lock().expect("concurrency registry lock");
        let gate = gates.entry(key.to_string()).or_insert_with(|| Gate {
            limit: 0,
            in_flight: 0,
            changed: watch::channel(0).0,
        });
        if gate.limit != limit {
            gate.limit = limit;
            // A raised limit may have room for waiters parked on the old
            // value. Each future release also sends a new value.
            gate.changed.send_replace(limit as u64);
        }
    }

    /// Wait for one permit under the latest limit installed for this key.
    /// `None` means the key has no configured limit and is unlimited.
    pub async fn acquire_stored(&self, key: &str) -> Option<Permit> {
        loop {
            let mut changed = {
                let gates = self.gates.lock().expect("concurrency registry lock");
                let gate = gates.get(key)?;
                if gate.limit == 0 {
                    return None;
                }
                if gate.in_flight < gate.limit {
                    let mut gates = gates;
                    let gate = gates.get_mut(key)?;
                    gate.in_flight += 1;
                    return Some(Permit {
                        gates: self.gates.clone(),
                        key: key.to_string(),
                    });
                }
                // Subscribe before releasing the registry lock: the watch
                // version guarantees no transition can be missed between the
                // capacity check and the await.
                gate.changed.subscribe()
            };
            changed.changed().await.ok();
        }
    }

    /// Convenience for standalone users: install then wait. The request path
    /// uses [`Registry::set_limit`] plus [`Registry::acquire_stored`] so a
    /// queued caller cannot overwrite a newer configuration.
    pub async fn acquire(&self, key: &str, limit: Option<usize>) -> Option<Permit> {
        let limit = limit.filter(|n| *n > 0);
        self.set_limit(key, limit);
        self.acquire_stored(key).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_gate_allows_only_the_configured_number() {
        let registry = Registry::default();
        registry.set_limit("p/key", Some(1));
        let first = registry.acquire_stored("p/key").await.unwrap();
        let pending = tokio::spawn({
            let registry = registry.clone();
            async move { registry.acquire_stored("p/key").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!pending.is_finished());
        drop(first);
        assert!(pending.await.unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn raising_the_limit_wakes_a_waiter_without_replacing_the_gate() {
        let registry = Registry::default();
        registry.set_limit("p/key", Some(1));
        let first = registry.acquire_stored("p/key").await.unwrap();
        let pending = tokio::spawn({
            let registry = registry.clone();
            async move { registry.acquire_stored("p/key").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!pending.is_finished());

        // The newest configuration raises the limit to two. The parked waiter
        // may now enter while the first request is still running; it cannot
        // lower the setting back to its stale value.
        registry.set_limit("p/key", Some(2));
        let raised = tokio::time::timeout(std::time::Duration::from_secs(1), pending)
            .await
            .expect("the raised limit must wake the parked waiter");
        let second = raised.unwrap().unwrap();
        drop(second);
        drop(first);
    }

    #[tokio::test]
    async fn lowering_the_limit_never_exceeds_the_new_value() {
        let registry = Registry::default();
        registry.set_limit("p/key", Some(2));
        let first = registry.acquire_stored("p/key").await.unwrap();
        let second = registry.acquire_stored("p/key").await.unwrap();
        let pending = tokio::spawn({
            let registry = registry.clone();
            async move { registry.acquire_stored("p/key").await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!pending.is_finished());

        // Lowering the limit to one does not cancel the two requests already
        // running, and no third request may enter until both old slots clear.
        registry.set_limit("p/key", Some(1));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!pending.is_finished());
        drop(first);
        assert!(!pending.is_finished(), "one request is still in flight");
        drop(second);
        let third = tokio::time::timeout(std::time::Duration::from_secs(1), pending)
            .await
            .expect("the lowered limit must release the waiter after both slots clear")
            .unwrap()
            .unwrap();
        drop(third);
    }

    #[tokio::test]
    async fn a_zero_limit_is_unlimited() {
        let registry = Registry::default();
        registry.set_limit("p/key", Some(0));
        assert!(registry.acquire_stored("p/key").await.is_none());
    }
}
