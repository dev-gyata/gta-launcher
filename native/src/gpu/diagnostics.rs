//! Opt-in bounded metadata only. Never owns guest memory, a runtime or GPU resources.
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};
pub const CAPACITY: usize = 128;
const TRANSFER_CAPACITY: usize = 64;
#[derive(Clone, Copy, Default, Serialize, Debug, PartialEq, Eq)]
pub struct Details {
    pub resource: u32,
    pub destination_resource: u32,
    pub address: u64,
    pub length: u64,
    pub flag: u64,
    pub allocation_address: u64,
    pub allocation_length: u64,
    pub query: u32,
    pub generation: u64,
    pub current_generation: u64,
    pub age_us: u64,
    pub opcode: u32,
    pub flag_value: u32,
}
#[derive(Clone, Serialize, Debug, PartialEq, Eq)]
pub struct Event {
    pub sequence: u64,
    pub elapsed_us: u64,
    pub kind: &'static str,
    #[serde(flatten)]
    pub details: Details,
}
struct State {
    started: Instant,
    sequence: u64,
    events: VecDeque<Event>,
    transfers: VecDeque<Event>,
    queries: VecDeque<Event>,
}
#[derive(Clone, Default)]
pub struct Recorder {
    inner: Option<Arc<Mutex<State>>>,
}
impl Recorder {
    pub const fn disabled() -> Self {
        Self { inner: None }
    }
    pub fn new(enabled: bool) -> Self {
        Self {
            inner: enabled.then(|| {
                Arc::new(Mutex::new(State {
                    started: Instant::now(),
                    sequence: 0,
                    events: VecDeque::with_capacity(CAPACITY),
                    transfers: VecDeque::with_capacity(TRANSFER_CAPACITY),
                    queries: VecDeque::with_capacity(TRANSFER_CAPACITY),
                }))
            }),
        }
    }
    pub fn enabled(&self) -> bool {
        self.inner.is_some()
    }
    pub fn record(&self, kind: &'static str, details: Details) {
        let Some(inner) = &self.inner else {
            return;
        };
        let mut state = inner.lock().unwrap();
        state.sequence = state.sequence.saturating_add(1);
        let event = Event {
            sequence: state.sequence,
            elapsed_us: state.started.elapsed().as_micros().min(u64::MAX as u128) as u64,
            kind,
            details,
        };
        if state.events.len() == CAPACITY {
            state.events.pop_front();
        }
        // A resource destruction burst can otherwise remove all ownership evidence
        // immediately before the allocator traps. Retain a separate bounded tail.
        let tail = if kind.contains("readback_") {
            Some(&mut state.transfers)
        } else if kind.starts_with("query_map_") {
            Some(&mut state.queries)
        } else {
            None
        };
        if let Some(tail) = tail {
            if tail.len() == TRANSFER_CAPACITY {
                tail.pop_front();
            }
            tail.push_back(event.clone());
        }
        state.events.push_back(event);
    }
    pub fn snapshot(&self) -> Vec<Event> {
        self.inner
            .as_ref()
            .map(|s| {
                let state = s.lock().unwrap();
                let mut events: Vec<_> = state
                    .events
                    .iter()
                    .chain(state.transfers.iter())
                    .chain(state.queries.iter())
                    .cloned()
                    .collect();
                events.sort_unstable_by_key(|event| event.sequence);
                events.dedup_by_key(|event| event.sequence);
                events
            })
            .unwrap_or_default()
    }
}
pub fn age_us(scheduled: Option<Instant>) -> u64 {
    scheduled
        .map(|s| s.elapsed().as_micros().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}
pub fn retain_first_error(slot: &mut String, message: &str) {
    if slot.is_empty() {
        slot.push_str(message);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_has_no_state_or_events() {
        let r = Recorder::default();
        assert!(!r.enabled());
        r.record("readback", Details::default());
        assert!(r.snapshot().is_empty());
    }
    #[test]
    fn destruction_bursts_do_not_erase_recent_readback_evidence() {
        let recorder = Recorder::new(true);
        recorder.record(
            "readback_scheduled",
            Details {
                address: 64,
                length: 16,
                ..Default::default()
            },
        );
        for _ in 0..(CAPACITY * 2) {
            recorder.record("destroy", Details::default());
        }
        let snapshot = recorder.snapshot();
        assert!(
            snapshot
                .iter()
                .any(|event| event.kind == "readback_scheduled")
        );
        assert!(snapshot.len() <= CAPACITY + 64);
        assert!(
            snapshot
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence)
        );
    }
    #[test]
    fn bounded_ordering_and_snapshot() {
        let r = Recorder::new(true);
        for n in 0..150 {
            r.record(
                "readback",
                Details {
                    resource: n,
                    ..Default::default()
                },
            );
        }
        let s = r.snapshot();
        assert_eq!(s.len(), CAPACITY);
        assert_eq!(s[0].sequence, 23);
        assert_eq!(s[127].sequence, 150);
        assert_eq!(s[0].details.resource, 22);
        assert!(
            s.windows(2)
                .all(|p| p[0].sequence + 1 == p[1].sequence && p[0].elapsed_us <= p[1].elapsed_us)
        );
        r.record("destroy", Details::default());
        assert_eq!(s[127].sequence, 150);
        assert_eq!(r.snapshot()[127].sequence, 151);
    }
    #[test]
    fn concurrent_recording_has_one_order() {
        let r = Recorder::new(true);
        let threads: Vec<_> = (0..4)
            .map(|id| {
                let r = r.clone();
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        r.record(
                            "query",
                            Details {
                                query: id,
                                ..Default::default()
                            },
                        );
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let s = r.snapshot();
        assert_eq!(s.len(), CAPACITY);
        assert_eq!(s[127].sequence, 400);
        assert!(s.windows(2).all(|p| p[0].sequence + 1 == p[1].sequence));
    }
    #[test]
    fn configuration_is_opt_in() {
        let config = serde_json::json!({"build_dir":"build","data":{},"cache_dir":"cache","support_dir":"support"});
        let off: crate::engine::RunConfig = serde_json::from_value(config.clone()).unwrap();
        assert!(!off.gpu_diagnostics);
        let mut config = config;
        config["gpu_diagnostics"] = true.into();
        let on: crate::engine::RunConfig = serde_json::from_value(config).unwrap();
        assert!(on.gpu_diagnostics);
    }
    #[test]
    fn first_error_retained() {
        let mut slot = String::new();
        retain_first_error(&mut slot, "first validation");
        retain_first_error(&mut slot, "later validation");
        assert_eq!(slot, "first validation");
    }
}
