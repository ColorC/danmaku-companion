use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::event::{Event, FieldValue};

const DEFAULT_HISTORY_CAPACITY: usize = 512;

/// Compact snapshot of a past event stored in [`GameState`]'s ring buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    pub kind: String,
    pub fields: BTreeMap<String, FieldValue>,
    pub t: f64,
}

/// Per-game state record with bounded history for condition queries.
#[derive(Debug, Clone)]
pub struct GameState {
    game: String,
    current: BTreeMap<String, FieldValue>,
    previous: BTreeMap<String, FieldValue>,
    /// Keys modified during the most recent `apply_event`.
    last_changed_keys: Vec<String>,
    /// Keys that existed *before* the most recent `apply_event` (for seed-on-first-feed).
    seeded_before_last: HashSet<String>,
    /// Total occurrences of each event kind in the current session.
    event_counts: BTreeMap<String, u64>,
    /// Last seen timestamp per event kind.
    last_event_time: BTreeMap<String, f64>,
    /// Bounded FIFO history of recent events (newest at back).
    history: VecDeque<EventRecord>,
    history_capacity: usize,
    total_events: u64,
    /// Start timestamp of the current active streak for each observed field (resets after >30s gap).
    field_active_since: BTreeMap<String, f64>,
    /// Most recent event timestamp carrying each field.
    field_last_seen: BTreeMap<String, f64>,
    /// Currently active mode flags for this game (e.g. `"rogue_is"`).
    active_modes: HashSet<String>,
}

impl GameState {
    pub fn new(game: impl Into<String>) -> Self {
        Self::with_capacity(game, DEFAULT_HISTORY_CAPACITY)
    }

    pub fn with_capacity(game: impl Into<String>, history_capacity: usize) -> Self {
        Self {
            game: game.into(),
            current: BTreeMap::new(),
            previous: BTreeMap::new(),
            last_changed_keys: Vec::new(),
            seeded_before_last: HashSet::new(),
            event_counts: BTreeMap::new(),
            last_event_time: BTreeMap::new(),
            history: VecDeque::with_capacity(history_capacity.min(1024)),
            history_capacity: history_capacity.max(1),
            total_events: 0,
            field_active_since: BTreeMap::new(),
            field_last_seen: BTreeMap::new(),
            active_modes: HashSet::new(),
        }
    }

    pub fn game(&self) -> &str {
        &self.game
    }

    pub fn total_events(&self) -> u64 {
        self.total_events
    }

    /// Update state with an incoming event.
    ///
    /// Maintains accurate `previous` vs `current` semantics: only fields present in
    /// `event.fields` differ between `previous` and `current` after this call.
    pub fn apply_event(&mut self, event: &Event) {
        // Sync previous snapshot for keys that changed on the *prior* event.
        for key in self.last_changed_keys.drain(..) {
            if let Some(val) = self.current.get(&key) {
                self.previous.insert(key.clone(), val.clone());
                self.seeded_before_last.insert(key);
            }
        }

        // Apply fields from the current event.
        for (k, v) in &event.fields {
            if !self.current.contains_key(k) {
                // First time seeing this field: not yet in `previous` or `seeded_before_last`.
                self.previous.remove(k);
            }
            let reset_streak = match self.field_last_seen.get(k) {
                None => true,
                Some(&prev_t) => event.t - prev_t > 30.0 || event.t < prev_t,
            };
            if reset_streak {
                self.field_active_since.insert(k.clone(), event.t);
            }
            self.field_last_seen.insert(k.clone(), event.t);
            self.current.insert(k.clone(), v.clone());
            self.last_changed_keys.push(k.clone());
        }

        // Update counts & timestamps.
        *self.event_counts.entry(event.kind.clone()).or_insert(0) += 1;
        self.last_event_time.insert(event.kind.clone(), event.t);
        self.total_events += 1;

        // Append to bounded history.
        if self.history.len() == self.history_capacity {
            self.history.pop_front();
        }
        self.history.push_back(EventRecord {
            kind: event.kind.clone(),
            fields: event.fields.clone(),
            t: event.t,
        });
    }

    /// Look up a field in current state.
    ///
    /// Supports implicit counter aliases:
    /// - `"count:<kind>"` returns the session count of `<kind>`
    /// - `"<kind>_count"` falls back to the session count of `<kind>` if not explicitly stored
    pub fn get(&self, field: &str) -> Option<FieldValue> {
        if let Some(v) = self.current.get(field) {
            return Some(v.clone());
        }
        if let Some(kind) = field.strip_prefix("count:") {
            return Some(FieldValue::Int(
                *self.event_counts.get(kind).unwrap_or(&0) as i64,
            ));
        }
        if let Some(kind) = field.strip_suffix("_count") {
            if let Some(&cnt) = self.event_counts.get(kind) {
                return Some(FieldValue::Int(cnt as i64));
            }
        }
        None
    }

    /// Borrow a directly stored current field without cloning.
    pub fn get_raw(&self, field: &str) -> Option<&FieldValue> {
        self.current.get(field)
    }

    /// Value of `field` immediately before the latest event.
    pub fn get_prev(&self, field: &str) -> Option<&FieldValue> {
        self.previous.get(field)
    }

    /// True if `field` had an established value *before* the latest event arrived.
    pub fn was_seeded_before_last(&self, field: &str) -> bool {
        self.seeded_before_last.contains(field)
    }

    /// True if `field` was explicitly carried by the latest event.
    pub fn was_updated_by_last(&self, field: &str) -> bool {
        self.last_changed_keys.iter().any(|k| k == field)
    }

    pub fn event_count(&self, kind: &str) -> u64 {
        *self.event_counts.get(kind).unwrap_or(&0)
    }

    pub fn last_event_time(&self, kind: &str) -> Option<f64> {
        self.last_event_time.get(kind).copied()
    }

    pub fn history(&self) -> &VecDeque<EventRecord> {
        &self.history
    }

    pub fn current_fields(&self) -> &BTreeMap<String, FieldValue> {
        &self.current
    }

    pub fn field_active_since(&self, field: &str) -> Option<f64> {
        self.field_active_since.get(field).copied()
    }

    pub fn field_last_seen(&self, field: &str) -> Option<f64> {
        self.field_last_seen.get(field).copied()
    }

    pub fn is_mode_active(&self, mode: &str) -> bool {
        self.active_modes.contains(mode)
    }

    pub fn set_mode(&mut self, mode: impl Into<String>, active: bool) {
        let m = mode.into();
        if active {
            self.active_modes.insert(m);
        } else {
            self.active_modes.remove(&m);
        }
    }

    pub fn active_modes(&self) -> &HashSet<String> {
        &self.active_modes
    }

    /// Count occurrences of `kind` within `[now - within_secs, now]`.
    pub fn count_recent(&self, kind: &str, within_secs: f64, now: f64) -> usize {
        let mut count = 0usize;
        for rec in self.history.iter().rev() {
            if now - rec.t > within_secs + 1e-9 {
                break;
            }
            if rec.kind == kind {
                count += 1;
            }
        }
        count
    }

    /// Count consecutive trailing occurrences of `kind` in history.
    ///
    /// - If `break_on` is empty, *any* event with a different `kind` breaks the streak.
    /// - If `break_on` is non-empty, only events whose `kind` is in `break_on` break
    ///   the streak; unrelated background events are skipped.
    pub fn consecutive_count(&self, kind: &str, break_on: &[String]) -> usize {
        let mut streak = 0usize;
        for rec in self.history.iter().rev() {
            if rec.kind == kind {
                streak += 1;
            } else if break_on.is_empty() || break_on.iter().any(|b| b == &rec.kind) {
                break;
            }
        }
        streak
    }

    /// Reset all state and history for a new run/session.
    pub fn reset_session(&mut self) {
        self.current.clear();
        self.previous.clear();
        self.last_changed_keys.clear();
        self.seeded_before_last.clear();
        self.event_counts.clear();
        self.last_event_time.clear();
        self.history.clear();
        self.total_events = 0;
        self.field_active_since.clear();
        self.field_last_seen.clear();
        self.active_modes.clear();
    }
}

/// Multi-game container of [`GameState`] instances.
#[derive(Debug, Default, Clone)]
pub struct GameStateStore {
    games: HashMap<String, GameState>,
    history_capacity: usize,
}

impl GameStateStore {
    pub fn new() -> Self {
        Self {
            games: HashMap::new(),
            history_capacity: DEFAULT_HISTORY_CAPACITY,
        }
    }

    pub fn with_history_capacity(history_capacity: usize) -> Self {
        Self {
            games: HashMap::new(),
            history_capacity: history_capacity.max(1),
        }
    }

    pub fn apply_event(&mut self, event: &Event) -> &GameState {
        let cap = self.history_capacity;
        let state = self
            .games
            .entry(event.game.clone())
            .or_insert_with(|| GameState::with_capacity(event.game.clone(), cap));
        state.apply_event(event);
        state
    }

    pub fn get(&self, game: &str) -> Option<&GameState> {
        self.games.get(game)
    }

    pub fn get_mut(&mut self, game: &str) -> Option<&mut GameState> {
        self.games.get_mut(game)
    }

    pub fn ensure_game(&mut self, game: &str) -> &mut GameState {
        let cap = self.history_capacity;
        self.games
            .entry(game.to_owned())
            .or_insert_with(|| GameState::with_capacity(game, cap))
    }

    pub fn reset_game(&mut self, game: &str) {
        if let Some(state) = self.games.get_mut(game) {
            state.reset_session();
        }
    }

    pub fn reset_all(&mut self) {
        for state in self.games.values_mut() {
            state.reset_session();
        }
    }
}
