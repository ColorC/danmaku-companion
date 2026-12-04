//! Core domain types and engine for `danmaku-companion`.
//!
//! Platform-independent: contains the unified [`Event`] model, per-game state
//! & history store ([`GameStateStore`]), data-driven [`TriggerEngine`], and
//! [`ContentPack`] serialization/deserialization.

pub mod event;
pub mod named_pools;
pub mod pack;
pub mod state;
pub mod trigger;

pub use event::{Event, EventScriptError, EventSource, FieldValue};
pub use named_pools::{NamedPoolBundle, NamedPoolStore};
pub use pack::{
    ContentPack, FixedDanmakuEntry, PackError, PackManifest, PackSourceRef, PackTracks,
    VoiceLineEntry,
};
pub use state::{EventRecord, GameState, GameStateStore};
pub use trigger::{
    ActionTemplate, AudioAction, AudioTrackKind, CancelPendingAction, CompareOp, Condition,
    Corner, CrossDirection, DanmakuAction, DanmakuMode, DedupPolicy, ImageAction, ImagePlacement,
    ResolvedAction, RgbaColor, RuleProvenance, RuleStatus, ScheduledAction, TriggerEngine,
    TriggerRule, ValueSource, WeightedDanmaku,
};
