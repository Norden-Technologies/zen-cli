//! Broker state: the in-memory command queue shared by HTTP handler threads.
//!
//! The legacy broker kept a dict of ad-hoc records (`state` strings, nullable
//! `result`/`error`, a `threading.Event`) plus a pending list under one
//! `threading.Condition`. This port keeps the same concurrency model -- one
//! mutex and one condition variable -- but makes the record state a typed
//! enum so impossible states cannot be constructed.

pub mod handlers;
pub mod server;

use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long an unclaimed or claimed command may linger before it is dropped.
pub const MAX_AGE: Duration = Duration::from_secs(300);

/// Lifecycle of one brokered command.
#[derive(Clone, Debug, PartialEq)]
pub enum CommandState {
    /// Waiting for the browser bridge to poll it.
    Queued,
    /// Claimed by a bridge client, waiting for its result.
    Claimed,
    /// The bridge answered: exactly one of `result`/`error` is meaningful.
    Done {
        /// Tool result payload when the bridge succeeded.
        result: Option<Value>,
        /// Error text when the bridge failed.
        error: Option<String>,
    },
}

/// One queued command.
#[derive(Clone, Debug)]
pub struct CommandRecord {
    /// Unique command id (32 lowercase hex characters).
    pub id: String,
    /// Broker command name, e.g. `list_tabs`.
    pub command: String,
    /// Command parameters as sent by the MCP server.
    pub params: Map<String, Value>,
    /// Current lifecycle state.
    pub state: CommandState,
    /// Bridge client that claimed the command, if any.
    pub client: Option<String>,
    /// Creation instant, used for staleness cleanup.
    pub created: Instant,
}

/// Shared mutable broker state (always accessed under the mutex).
#[derive(Debug, Default)]
pub struct State {
    /// Command records by id.
    pub commands: HashMap<String, CommandRecord>,
    /// Ids waiting to be claimed, in submission order.
    pub pending: VecDeque<String>,
    /// Last time a bridge polled, if ever.
    pub last_bridge_seen: Option<Instant>,
    /// Client name of the last bridge that polled.
    pub last_bridge_client: Option<String>,
}

/// Outcome of waiting for a command to complete.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The bridge answered.
    Completed {
        /// Result payload (bridge success).
        result: Option<Value>,
        /// Error text (bridge failure).
        error: Option<String>,
        /// Bridge client that claimed the command, if any.
        client: Option<String>,
    },
    /// No answer arrived before the deadline.
    TimedOut {
        /// The command id that timed out.
        id: String,
    },
}

/// Snapshot returned by `GET /health`.
#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    /// Number of commands waiting for the bridge.
    pub queued: usize,
    /// Last bridge client name.
    pub bridge: Option<String>,
    /// Seconds since the bridge last polled, rounded like Python's `round(x, 1)`.
    pub bridge_age: Option<f64>,
}

/// Mutex + condition variable guarding [`State`].
#[derive(Debug, Default)]
pub struct BrokerState {
    inner: Mutex<State>,
    changed: Condvar,
}

impl BrokerState {
    /// Create an empty state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Lock the state, recovering from a poisoned mutex (the broker must not
    /// die because one handler thread panicked).
    #[inline(never)]
    pub fn lock(&self) -> MutexGuard<'_, State> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Drop records older than [`MAX_AGE`] and prune the pending queue.
    pub fn cleanup_locked(&self, state: &mut State) {
        let now = Instant::now();
        let stale: Vec<String> = state
            .commands
            .iter()
            .filter(|(_, record)| now.duration_since(record.created) > MAX_AGE)
            .map(|(id, _)| id.clone())
            .collect();
        if stale.is_empty() {
            return;
        }
        for id in stale {
            state.commands.remove(&id);
        }
        state.pending.retain(|id| state.commands.contains_key(id));
        self.changed.notify_all();
    }

    /// Register a command and wake any waiters.
    pub fn submit(&self, id: String, command: String, params: Map<String, Value>) {
        let mut state = self.lock();
        state.commands.insert(
            id.clone(),
            CommandRecord {
                id: id.clone(),
                command,
                params,
                state: CommandState::Queued,
                client: None,
                created: Instant::now(),
            },
        );
        state.pending.push_back(id);
        self.changed.notify_all();
    }

    /// Block until `id` completes or `timeout` elapses.
    ///
    /// On timeout the record is removed; a result arriving afterwards is
    /// rejected by `complete` exactly like the legacy broker's 404.
    pub fn wait(&self, id: &str, timeout: Duration) -> Outcome {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        loop {
            match state.commands.get(id).map(|record| record.state.clone()) {
                Some(CommandState::Done { result, error }) => {
                    let client = state.commands.remove(id).and_then(|record| record.client);
                    return Outcome::Completed {
                        result,
                        error,
                        client,
                    };
                }
                Some(_) => {}
                None => return Outcome::TimedOut { id: id.to_string() },
            }
            let now = Instant::now();
            if now >= deadline {
                state.commands.remove(id);
                state.pending.retain(|pending| pending != id);
                return Outcome::TimedOut { id: id.to_string() };
            }
            let wait = deadline - now;
            state = self
                .changed
                .wait_timeout(state, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    /// Claim every queued command for `client`; returns the payloads in
    /// submission order exactly as the browser bridge expects them.
    pub fn claim(&self, client: &str) -> Vec<Value> {
        let mut state = self.lock();
        state.last_bridge_seen = Some(Instant::now());
        state.last_bridge_client = Some(client.to_string());
        self.cleanup_locked(&mut state);

        let ids: Vec<String> = state.pending.iter().cloned().collect();
        let mut claimed = Vec::new();
        for id in ids {
            if let Some(record) = state.commands.get_mut(&id) {
                if record.state == CommandState::Queued {
                    record.state = CommandState::Claimed;
                    record.client = Some(client.to_string());
                    claimed.push(serde_json::json!({
                        "id": record.id,
                        "command": record.command,
                        "params": record.params,
                    }));
                }
            }
        }
        let State {
            commands, pending, ..
        } = &mut *state;
        pending.retain(|id| {
            commands
                .get(id)
                .map(|record| record.state == CommandState::Queued)
                .unwrap_or(false)
        });
        claimed
    }

    /// Complete a command. Returns `false` when the id is unknown (already
    /// timed out or consumed).
    pub fn complete(
        &self,
        id: &str,
        ok: bool,
        result: Option<Value>,
        error: Option<String>,
    ) -> bool {
        let mut state = self.lock();
        let Some(record) = state.commands.get_mut(id) else {
            return false;
        };
        record.state = CommandState::Done {
            result: if ok { result } else { None },
            error: if ok {
                None
            } else {
                Some(error.unwrap_or_else(|| "unknown error".to_string()))
            },
        };
        state.pending.retain(|pending| pending != id);
        self.changed.notify_all();
        true
    }

    /// Snapshot for `GET /health`.
    pub fn health(&self) -> Health {
        let mut state = self.lock();
        self.cleanup_locked(&mut state);
        Health {
            queued: state.pending.len(),
            bridge: state.last_bridge_client.clone(),
            bridge_age: state
                .last_bridge_seen
                .map(|seen| round_half_even(seen.elapsed().as_secs_f64(), 1)),
        }
    }
}

/// Round like Python's `round(value, digits)`: half to even.
pub fn round_half_even(value: f64, digits: usize) -> f64 {
    let text = format!("{value:.digits$}");
    text.parse().unwrap_or(value)
}

/// Generate a 32-character hex command id.
///
/// Uses `/dev/urandom` when available and falls back to a monotonic
/// time/counter mix so ids stay unique in every environment.
pub fn new_command_id() -> String {
    command_id_from(std::path::Path::new("/dev/urandom"))
}

/// Read 16 bytes from `path` and hex-encode them, falling back to
/// [`fallback_command_id`] when the source cannot be opened or is short.
///
/// Taking the path as a parameter keeps the error paths testable without
/// touching the real device.
pub fn command_id_from(path: &std::path::Path) -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = std::fs::File::open(path) {
        if file.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        }
    }
    fallback_command_id()
}

/// Monotonic fallback id, used when `/dev/urandom` cannot be read.
pub fn fallback_command_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:032x}{counter:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn params() -> Map<String, Value> {
        json!({"workspace": "Work"})
            .as_object()
            .cloned()
            .unwrap_or_default()
    }

    #[test]
    fn submit_then_complete_delivers_the_result() {
        let state = BrokerState::new();
        state.submit("abc".into(), "list_tabs".into(), params());
        assert!(state.complete("abc", true, Some(json!([1, 2])), None));
        assert_eq!(
            state.wait("abc", Duration::from_secs(1)),
            Outcome::Completed {
                result: Some(json!([1, 2])),
                error: None,
                client: None
            }
        );
        // consumed
        assert!(!state.complete("abc", true, None, None));
    }

    #[test]
    fn wait_times_out_and_removes_the_record() {
        let state = BrokerState::new();
        state.submit("abc".into(), "introspect".into(), params());
        let started = Instant::now();
        let outcome = state.wait("abc", Duration::from_millis(50));
        assert_eq!(outcome, Outcome::TimedOut { id: "abc".into() });
        assert!(started.elapsed() >= Duration::from_millis(40));
        assert!(!state.lock().commands.contains_key("abc"));
        assert!(!state.complete("abc", true, None, None));
    }

    #[test]
    fn wait_wakes_up_when_completed_from_another_thread() {
        let state = std::sync::Arc::new(BrokerState::new());
        state.submit("abc".into(), "close_tab".into(), params());
        let other = state.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            other.complete("abc", false, None, Some("boom".into()))
        });
        let outcome = state.wait("abc", Duration::from_secs(5));
        assert_eq!(
            outcome,
            Outcome::Completed {
                result: None,
                error: Some("boom".into()),
                client: None
            }
        );
        assert!(handle.join().unwrap());
    }

    #[test]
    fn claim_hands_out_queued_commands_once() {
        let state = BrokerState::new();
        state.submit("a".into(), "list_tabs".into(), params());
        state.submit("b".into(), "open_tab".into(), params());
        let claimed = state.claim("bridge-1");
        assert_eq!(claimed.len(), 2);
        assert_eq!(claimed[0]["id"], "a");
        assert_eq!(claimed[0]["command"], "list_tabs");
        assert_eq!(claimed[0]["params"], json!({"workspace": "Work"}));
        assert!(
            state.claim("bridge-1").is_empty(),
            "claimed commands are not re-handed out"
        );
        let locked = state.lock();
        assert_eq!(locked.pending.len(), 0);
        assert_eq!(locked.commands["a"].state, CommandState::Claimed);
        assert_eq!(locked.last_bridge_client.as_deref(), Some("bridge-1"));
    }

    #[test]
    fn claim_records_bridge_presence() {
        let state = BrokerState::new();
        state.claim("bridge-9");
        let health = state.health();
        assert_eq!(health.queued, 0);
        assert_eq!(health.bridge.as_deref(), Some("bridge-9"));
        assert!(health.bridge_age.unwrap() >= 0.0);
    }

    #[test]
    fn cleanup_drops_stale_records() {
        let state = BrokerState::new();
        state.submit("old".into(), "introspect".into(), params());
        state.submit("new".into(), "introspect".into(), params());
        {
            let mut locked = state.lock();
            locked.commands.get_mut("old").unwrap().created =
                Instant::now() - MAX_AGE - Duration::from_secs(1);
        }
        let mut locked = state.lock();
        state.cleanup_locked(&mut locked);
        assert!(!locked.commands.contains_key("old"));
        assert!(locked.commands.contains_key("new"));
        assert_eq!(locked.pending.len(), 1);
    }

    #[test]
    fn health_rounds_like_python() {
        // Values cross-checked against Python 3.13: round(0.25, 1) == 0.2,
        // round(0.35, 1) == 0.3, round(1.24, 1) == 1.2, round(12.345, 2) == 12.35,
        // round(2.675, 2) == 2.67 (binary representation effects included).
        assert_eq!(round_half_even(0.25, 1), 0.2);
        assert_eq!(round_half_even(0.35, 1), 0.3);
        assert_eq!(round_half_even(1.24, 1), 1.2);
        assert_eq!(round_half_even(12.345, 2), 12.35);
        assert_eq!(round_half_even(2.675, 2), 2.67);
    }

    #[test]
    fn command_ids_are_unique_hex() {
        let first = new_command_id();
        let second = new_command_id();
        assert_ne!(first, second);
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn command_id_source_falls_back_on_unreadable_paths() {
        // missing file: open fails
        let missing = command_id_from(std::path::Path::new("/nonexistent/urandom"));
        assert!(missing.len() > 32);
        // directory: open succeeds, read_exact fails
        let directory = command_id_from(std::path::Path::new("/tmp"));
        assert!(directory.len() > 32);
        // real device: 16 bytes -> 32 hex chars
        let device = command_id_from(std::path::Path::new("/dev/urandom"));
        assert_eq!(device.len(), 32);
    }

    #[test]
    fn fallback_ids_are_unique_hex() {
        let first = fallback_command_id();
        let second = fallback_command_id();
        assert_ne!(first, second);
        assert!(first.len() > 32);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn complete_without_an_error_text_uses_the_default() {
        let state = BrokerState::new();
        state.submit("x".into(), "introspect".into(), params());
        assert!(state.complete("x", false, None, None));
        assert_eq!(
            state.wait("x", Duration::from_millis(1)),
            Outcome::Completed {
                result: None,
                error: Some("unknown error".into()),
                client: None
            }
        );
    }

    #[test]
    fn claim_skips_dangling_and_claimed_pending_ids() {
        let state = BrokerState::new();
        state.submit("a".into(), "x".into(), params());
        {
            let mut locked = state.lock();
            locked.pending.push_back("ghost".into());
            locked.commands.get_mut("a").unwrap().state = CommandState::Claimed;
        }
        assert!(state.claim("bridge").is_empty());
        assert_eq!(state.lock().pending.len(), 0);
    }

    #[test]
    fn waiting_for_an_unknown_command_times_out() {
        let state = BrokerState::new();
        assert_eq!(
            state.wait("missing", Duration::from_millis(1)),
            Outcome::TimedOut {
                id: "missing".into()
            }
        );
    }

    #[test]
    fn poisoned_condvar_wait_is_recovered() {
        let state = std::sync::Arc::new(BrokerState::new());
        state.submit("x".into(), "introspect".into(), params());
        let waiter = state.clone();
        let handle = std::thread::spawn(move || waiter.wait("x", Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));
        let poisoner = state.clone();
        let panicker = std::thread::spawn(move || {
            let _guard = poisoner.lock();
            panic!("poison while a waiter is blocked");
        });
        assert!(panicker.join().is_err());
        // Completing the command wakes the waiter; its wait_timeout returns a
        // poisoned LockResult which must be recovered, not panic.
        assert!(state.complete("x", true, Some(json!({"done": true})), None));
        assert_eq!(
            handle.join().unwrap(),
            Outcome::Completed {
                result: Some(json!({"done": true})),
                error: None,
                client: None
            }
        );
    }

    #[test]
    fn poisoned_lock_is_recovered() {
        let state = std::sync::Arc::new(BrokerState::new());
        let other = state.clone();
        let handle = std::thread::spawn(move || {
            let _guard = other.lock();
            panic!("poison the mutex");
        });
        assert!(handle.join().is_err());
        // must not panic
        let health = state.health();
        assert_eq!(health.queued, 0);
    }
}
