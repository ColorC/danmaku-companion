use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::event::{Event, FieldValue};
use crate::named_pools::{NamedPoolBundle, NamedPoolStore};
use crate::pack::{ContentPack, FixedDanmakuEntry, PackError, VoiceLineEntry};
use crate::state::{GameState, GameStateStore};

/// Deterministic fast PRNG (SplitMix64) so trigger probability & weighted pools are reproducible.
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Returns a uniform float in `[0.0, 1.0)`.
    fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

/// RGBA color supporting `#RRGGBB`, `#RRGGBBAA`, or `[r, g, b, a]` in JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const GOLD: Self = Self::rgb(255, 215, 0);
    pub const RED: Self = Self::rgb(255, 72, 72);
    pub const CYAN: Self = Self::rgb(80, 224, 255);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn to_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    pub fn parse_hex(s: &str) -> Result<Self, String> {
        let hex = s.strip_prefix('#').unwrap_or(s);
        match hex.len() {
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).map_err(|e| e.to_string())?;
                let g = u8::from_str_radix(&hex[2..4], 16).map_err(|e| e.to_string())?;
                let b = u8::from_str_radix(&hex[4..6], 16).map_err(|e| e.to_string())?;
                Ok(Self::rgb(r, g, b))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).map_err(|e| e.to_string())?;
                let g = u8::from_str_radix(&hex[2..4], 16).map_err(|e| e.to_string())?;
                let b = u8::from_str_radix(&hex[4..6], 16).map_err(|e| e.to_string())?;
                let a = u8::from_str_radix(&hex[6..8], 16).map_err(|e| e.to_string())?;
                Ok(Self::rgba(r, g, b, a))
            }
            _ => Err(format!("invalid hex color '{s}'")),
        }
    }
}

impl Default for RgbaColor {
    fn default() -> Self {
        Self::WHITE
    }
}

impl Serialize for RgbaColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.a == 255 {
            serializer.serialize_str(&format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b))
        } else {
            serializer.serialize_str(&format!(
                "#{:02X}{:02X}{:02X}{:02X}",
                self.r, self.g, self.b, self.a
            ))
        }
    }
}

impl<'de> Deserialize<'de> for RgbaColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ColorVisitor;
        impl<'de> serde::de::Visitor<'de> for ColorVisitor {
            type Value = RgbaColor;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a '#RRGGBB'/'#RRGGBBAA' string or [r, g, b, a] array")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                RgbaColor::parse_hex(v).map_err(E::custom)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let r: u8 = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                let g: u8 = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
                let b: u8 = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(2, &self))?;
                let a: u8 = seq.next_element()?.unwrap_or(255);
                Ok(RgbaColor::rgba(r, g, b, a))
            }
        }
        deserializer.deserialize_any(ColorVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DanmakuMode {
    #[default]
    Scroll,
    Top,
    Bottom,
    Sidebar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImagePlacement {
    #[default]
    Scroll,
    Top,
    Bottom,
    Corner {
        corner: Corner,
        #[serde(default)]
        margin_px: f32,
    },
    Normalized {
        x: f32,
        y: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTrackKind {
    #[default]
    Sfx,
    Bgm,
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueSource {
    #[default]
    EventOrState,
    Event,
    State,
    PrevState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    ContainsAny,
    ContainsAll,
    In,
    NotIn,
    Exists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossDirection {
    Above,
    Below,
}

/// Composable condition evaluated against an incoming [`Event`] and [`GameState`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Condition {
    EventKind {
        kind: String,
    },
    EventKindIn {
        kinds: Vec<String>,
    },
    Field {
        field: String,
        #[serde(default)]
        source: ValueSource,
        op: CompareOp,
        #[serde(default = "null_field_value")]
        value: FieldValue,
    },
    ThresholdCrossed {
        field: String,
        direction: CrossDirection,
        threshold: f64,
    },
    ThresholdLevels {
        field: String,
        direction: CrossDirection,
        levels: Vec<f64>,
    },
    /// Triggers when a numeric field updated by the current event changed from its previous value
    /// by `delta = current - previous` within `[min_delta, max_delta]`.
    FieldDelta {
        field: String,
        #[serde(default)]
        min_delta: Option<f64>,
        #[serde(default)]
        max_delta: Option<f64>,
    },
    RecentEventCount {
        kind: String,
        within_secs: f64,
        min_count: usize,
    },
    /// Counts recent events within `[now - within_secs, now]` whose `kind` (if set) matches and
    /// whose event field satisfies `(op, value)`.
    RecentFieldCount {
        #[serde(default)]
        kind: Option<String>,
        field: String,
        op: CompareOp,
        #[serde(default = "null_field_value")]
        value: FieldValue,
        within_secs: f64,
        min_count: usize,
    },
    ConsecutiveEvents {
        kind: String,
        min_streak: usize,
        #[serde(default)]
        break_on: Vec<String>,
    },
    StoryAnchor {
        story_id: String,
        line_index: u32,
    },
    /// True if `field` has been continuously observed in state for at least `min_age_secs`
    /// and (if set) was last updated within `max_stale_secs`.
    FieldAge {
        field: String,
        #[serde(default)]
        min_age_secs: Option<f64>,
        #[serde(default)]
        max_stale_secs: Option<f64>,
    },
    /// True if the named game mode flag (e.g. `"rogue_is"`) is currently active.
    ModeActive {
        mode: String,
    },
    /// Edge-triggered condition: tracks a per-(rule, game, key) boolean latch and returns `true`
    /// ONLY on the `false -> true` transition.
    RisingEdge {
        #[serde(default = "default_edge_key")]
        key: String,
        condition: Box<Condition>,
        #[serde(default)]
        reset_when: Option<Box<Condition>>,
        #[serde(default)]
        require_prior_false: bool,
    },
    /// True if `field` has a non-empty pool in the engine's named pool store under `pool_namespace`,
    /// optionally bounded by freshness `max_stale_secs`.
    FieldHasPool {
        field: String,
        #[serde(default)]
        source: ValueSource,
        pool_namespace: String,
        #[serde(default)]
        max_stale_secs: Option<f64>,
    },
    All {
        conditions: Vec<Condition>,
    },
    Any {
        conditions: Vec<Condition>,
    },
    Not {
        condition: Box<Condition>,
    },
}

fn null_field_value() -> FieldValue {
    FieldValue::Null
}

fn default_edge_key() -> String {
    "default".to_owned()
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DedupPolicy {
    #[default]
    None,
    OncePerSession,
    OncePerKey {
        field: String,
    },
    Window {
        secs: f64,
        #[serde(default)]
        key_field: Option<String>,
    },
}

fn default_font_size() -> f32 {
    28.0
}

fn default_image_duration() -> f64 {
    3.0
}

fn default_opacity() -> f32 {
    1.0
}

fn default_weight() -> f64 {
    1.0
}

fn default_pool_count() -> usize {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DanmakuAction {
    pub text: String,
    #[serde(default)]
    pub mode: DanmakuMode,
    #[serde(default)]
    pub color: RgbaColor,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default)]
    pub delay_secs: f64,
    #[serde(default)]
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeightedDanmaku {
    pub text: String,
    #[serde(default = "default_weight")]
    pub weight: f64,
    #[serde(default)]
    pub mode: DanmakuMode,
    #[serde(default)]
    pub color: RgbaColor,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default)]
    pub delay_secs: f64,
    #[serde(default)]
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageAction {
    pub asset: String,
    #[serde(default)]
    pub placement: ImagePlacement,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub height: Option<f32>,
    #[serde(default = "default_image_duration")]
    pub duration_secs: f64,
    #[serde(default)]
    pub delay_secs: f64,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioAction {
    #[serde(default)]
    pub track: AudioTrackKind,
    pub asset: String,
    #[serde(default)]
    pub volume_db: f32,
    #[serde(default)]
    pub delay_secs: f64,
    #[serde(default)]
    pub looping: bool,
    #[serde(default)]
    pub duck_bgm_db: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CancelPendingAction {
    /// If empty, cancels all pending delayed actions with `fire_at > event.t`.
    /// Otherwise cancels only pending actions whose `rule_id` is listed here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_ids: Vec<String>,
    #[serde(default)]
    pub delay_secs: f64,
    /// Also wipe danmaku/stickers that are already on screen (e.g. on blackout), instead of
    /// letting them scroll across the black frame. Hosts map this to the overlay's clear-all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_on_screen: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionTemplate {
    Danmaku(DanmakuAction),
    DanmakuPool {
        #[serde(default = "default_pool_count")]
        count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_count: Option<usize>,
        #[serde(default)]
        stagger_secs: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delay_min_secs: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delay_max_secs: Option<f64>,
        choices: Vec<WeightedDanmaku>,
    },
    /// Generic entity/field-keyed danmaku pool: reads `key_field` from event/state and prioritizes
    /// drawing from the matching entry in inline `pools` or engine-level `named_pools[pool_namespace]`,
    /// falling back to `fallback_choices` when absent or stale.
    FieldDanmakuPool {
        key_field: String,
        #[serde(default)]
        key_source: ValueSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_key_stale_secs: Option<f64>,
        #[serde(default)]
        pool_namespace: String,
        #[serde(default = "default_pool_count")]
        count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_count: Option<usize>,
        #[serde(default)]
        stagger_secs: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delay_min_secs: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delay_max_secs: Option<f64>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        pools: BTreeMap<String, Vec<WeightedDanmaku>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fallback_choices: Vec<WeightedDanmaku>,
    },
    Image(ImageAction),
    Audio(AudioAction),
    CancelPending(CancelPendingAction),
}

/// Concrete action ready to dispatch to overlay or audio engine.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedAction {
    Danmaku(DanmakuAction),
    Image(ImageAction),
    Audio(AudioAction),
    CancelPending(CancelPendingAction),
}

/// Output item emitted by [`TriggerEngine::process`].
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledAction {
    pub rule_id: String,
    pub priority: i32,
    /// Relative delay after the triggering event's timestamp.
    pub delay_secs: f64,
    /// Absolute target time (`event.t + delay_secs`).
    pub fire_at: f64,
    pub action: ResolvedAction,
}

fn default_probability() -> f64 {
    1.0
}

fn default_enabled() -> bool {
    true
}

/// Provenance metadata documenting which videos/segments a formulaic rule was induced from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleProvenance {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub videos: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_danmaku_count: Option<u32>,
}

/// Data-driven trigger rule definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerRule {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<RuleProvenance>,
    #[serde(default)]
    pub game: Option<String>,
    /// Fast pre-filter on `event.kind`. Empty means match any event kind.
    #[serde(default)]
    pub event_kinds: Vec<String>,
    /// Mode flags that must all be active in `GameState` for this rule to fire (e.g. `["rogue_is"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_modes: Vec<String>,
    /// Mode flags activated in `GameState` when this rule fires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub activates_modes: Vec<String>,
    /// Mode flags deactivated in `GameState` when this rule fires.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deactivates_modes: Vec<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default = "default_probability")]
    pub probability: f64,
    #[serde(default)]
    pub cooldown_secs: f64,
    #[serde(default)]
    pub cooldown_group: Option<String>,
    #[serde(default)]
    pub group_cooldown_secs: f64,
    #[serde(default)]
    pub dedup: DedupPolicy,
    #[serde(default)]
    pub priority: i32,
    /// If true and this rule fires, stop evaluating lower-priority rules for this event.
    #[serde(default)]
    pub exclusive: bool,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// If true, threshold rules ignore the very first observed value of a field (baseline seed).
    #[serde(default = "default_enabled")]
    pub seed_on_first_feed: bool,
    #[serde(default)]
    pub actions: Vec<ActionTemplate>,
}

impl TriggerRule {
    pub fn referenced_assets(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for a in &self.actions {
            match a {
                ActionTemplate::Image(img) => out.push(img.asset.as_str()),
                ActionTemplate::Audio(aud) => out.push(aud.asset.as_str()),
                ActionTemplate::Danmaku(_)
                | ActionTemplate::DanmakuPool { .. }
                | ActionTemplate::FieldDanmakuPool { .. }
                | ActionTemplate::CancelPending(_) => {}
            }
        }
        out
    }
}

/// Lightweight status summary for settings UI per-rule switches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleStatus {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AnchorKey {
    game: String,
    story_id: String,
    line_index: u32,
}

struct StoredRule {
    rule: TriggerRule,
    order: usize,
}

/// Core stateful trigger evaluation engine.
pub struct TriggerEngine {
    rules: Vec<StoredRule>,
    rule_index_by_id: HashMap<String, usize>,
    state_store: GameStateStore,
    rng: SplitMix64,
    max_rules_per_event: Option<usize>,

    // Runtime cooldown & dedup tracking
    rule_last_fire: HashMap<(String, String), f64>,
    group_last_fire: HashMap<(String, String), f64>,
    dedup_once_session: HashSet<(String, String)>,
    dedup_once_key: HashSet<(String, String, String)>,
    dedup_window: HashMap<(String, String, String), f64>,
    fired_threshold_levels: HashSet<(String, String, usize)>,
    /// Per-(rule_id, game, latch_key) state for `Condition::RisingEdge`.
    edge_states: HashMap<(String, String, String), bool>,
    /// Generic field-keyed named danmaku pools (`namespace -> key -> choices`).
    named_pools: NamedPoolStore,

    // Fixed story danmaku & voice tracks indexed by anchor
    fixed_danmaku_enabled: bool,
    voice_enabled: bool,
    fixed_danmaku: HashMap<AnchorKey, Vec<FixedDanmakuEntry>>,
    voice_lines: HashMap<AnchorKey, Vec<VoiceLineEntry>>,
    fired_anchors: HashSet<AnchorKey>,
}

impl Default for TriggerEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TriggerEngine {
    pub fn new() -> Self {
        Self::with_seed(0xD4A1_C0DE_5EED_0001)
    }

    pub fn with_seed(seed: u64) -> Self {
        Self {
            rules: Vec::new(),
            rule_index_by_id: HashMap::new(),
            state_store: GameStateStore::new(),
            rng: SplitMix64::new(seed),
            max_rules_per_event: None,
            rule_last_fire: HashMap::new(),
            group_last_fire: HashMap::new(),
            dedup_once_session: HashSet::new(),
            dedup_once_key: HashSet::new(),
            dedup_window: HashMap::new(),
            fired_threshold_levels: HashSet::new(),
            edge_states: HashMap::new(),
            named_pools: NamedPoolStore::new(),
            fixed_danmaku_enabled: true,
            voice_enabled: true,
            fixed_danmaku: HashMap::new(),
            voice_lines: HashMap::new(),
            fired_anchors: HashSet::new(),
        }
    }

    pub fn set_max_rules_per_event(&mut self, max: Option<usize>) {
        self.max_rules_per_event = max;
    }

    pub fn set_fixed_danmaku_enabled(&mut self, enabled: bool) {
        self.fixed_danmaku_enabled = enabled;
    }

    pub fn set_voice_enabled(&mut self, enabled: bool) {
        self.voice_enabled = enabled;
    }

    /// Allow a previously fired `(game, story_id, line_index)` anchor to fire again (e.g. live rewind).
    pub fn allow_anchor_replay(&mut self, game: &str, story_id: &str, line_index: u32) {
        self.fired_anchors.remove(&AnchorKey {
            game: game.to_owned(),
            story_id: story_id.to_owned(),
            line_index,
        });
    }

    pub fn state_store(&self) -> &GameStateStore {
        &self.state_store
    }

    pub fn set_mode(&mut self, game: &str, mode: impl Into<String>, active: bool) {
        self.state_store.ensure_game(game).set_mode(mode, active);
    }

    pub fn is_mode_active(&self, game: &str, mode: &str) -> bool {
        self.state_store
            .get(game)
            .is_some_and(|st| st.is_mode_active(mode))
    }

    pub fn add_rule(&mut self, rule: TriggerRule) {
        let order = self.rules.len();
        self.rules.push(StoredRule { rule, order });
        self.rebuild_rule_order();
    }

    pub fn add_rules<I: IntoIterator<Item = TriggerRule>>(&mut self, rules: I) {
        for r in rules {
            let order = self.rules.len();
            self.rules.push(StoredRule { rule: r, order });
        }
        self.rebuild_rule_order();
    }

    pub fn load_named_pools(&mut self, bundle: &NamedPoolBundle) {
        self.named_pools.merge_bundle(bundle);
    }

    pub fn load_named_pools_file(&mut self, path: &Path) -> Result<(), PackError> {
        let bundle = NamedPoolBundle::load_file(path)?;
        self.named_pools.merge_bundle(&bundle);
        Ok(())
    }

    pub fn named_pools(&self) -> &NamedPoolStore {
        &self.named_pools
    }

    pub fn named_pools_mut(&mut self) -> &mut NamedPoolStore {
        &mut self.named_pools
    }

    /// Load all formulaic rules, fixed danmaku entries, and voice tracks from a [`ContentPack`].
    pub fn load_pack(&mut self, pack: &ContentPack) {
        if !pack.named_pools.is_empty() {
            self.named_pools.merge_bundle(&pack.named_pools);
        }
        let pack_game = pack.manifest.game.clone();
        for mut rule in pack.rules.clone() {
            if rule.game.is_none() && pack_game != "generic" && pack_game != "*" {
                rule.game = Some(pack_game.clone());
            }
            let order = self.rules.len();
            self.rules.push(StoredRule { rule, order });
        }
        self.rebuild_rule_order();

        for entry in &pack.fixed_danmaku {
            let key = AnchorKey {
                game: pack_game.clone(),
                story_id: entry.story_id.clone(),
                line_index: entry.line_index,
            };
            self.fixed_danmaku
                .entry(key)
                .or_default()
                .push(entry.clone());
        }

        for voice in &pack.voice_lines {
            let key = AnchorKey {
                game: pack_game.clone(),
                story_id: voice.story_id.clone(),
                line_index: voice.line_index,
            };
            self.voice_lines.entry(key).or_default().push(voice.clone());
        }
    }

    fn rebuild_rule_order(&mut self) {
        self.rules.sort_by(|a, b| {
            b.rule
                .priority
                .cmp(&a.rule.priority)
                .then_with(|| a.order.cmp(&b.order))
        });
        self.rule_index_by_id.clear();
        for (idx, stored) in self.rules.iter().enumerate() {
            self.rule_index_by_id.insert(stored.rule.id.clone(), idx);
        }
    }

    pub fn set_rule_enabled(&mut self, rule_id: &str, enabled: bool) -> bool {
        if let Some(&idx) = self.rule_index_by_id.get(rule_id) {
            self.rules[idx].rule.enabled = enabled;
            true
        } else {
            false
        }
    }

    pub fn is_rule_enabled(&self, rule_id: &str) -> Option<bool> {
        self.rule_index_by_id
            .get(rule_id)
            .map(|&idx| self.rules[idx].rule.enabled)
    }

    pub fn rule_statuses(&self) -> Vec<RuleStatus> {
        self.rules
            .iter()
            .map(|s| RuleStatus {
                id: s.rule.id.clone(),
                name: if s.rule.name.is_empty() {
                    s.rule.id.clone()
                } else {
                    s.rule.name.clone()
                },
                description: s.rule.description.clone(),
                enabled: s.rule.enabled,
                priority: s.rule.priority,
            })
            .collect()
    }

    /// Reset session state, once-per-session dedup, threshold levels, and fired story anchors.
    pub fn reset_session(&mut self, game: Option<&str>) {
        match game {
            Some(g) => {
                self.state_store.reset_game(g);
                self.rule_last_fire.retain(|(_, gm), _| gm != g);
                self.group_last_fire.retain(|(_, gm), _| gm != g);
                self.dedup_once_session.retain(|(_, gm)| gm != g);
                self.dedup_once_key.retain(|(_, gm, _)| gm != g);
                self.dedup_window.retain(|(_, gm, _), _| gm != g);
                self.fired_threshold_levels.retain(|(_, gm, _)| gm != g);
                self.edge_states.retain(|(_, gm, _), _| gm != g);
                self.fired_anchors.retain(|k| k.game != g);
                self.named_pools.clear_recent();
            }
            None => {
                self.state_store.reset_all();
                self.rule_last_fire.clear();
                self.group_last_fire.clear();
                self.dedup_once_session.clear();
                self.dedup_once_key.clear();
                self.dedup_window.clear();
                self.fired_threshold_levels.clear();
                self.edge_states.clear();
                self.fired_anchors.clear();
                self.named_pools.clear_recent();
            }
        }
    }

    /// Ingest an event, update per-game state/history, evaluate rules & tracks, and emit actions.
    pub fn process(&mut self, event: &Event) -> Vec<ScheduledAction> {
        self.state_store.apply_event(event);

        let mut emitted = Vec::new();
        let mut fired_rule_count = 0usize;

        // Evaluate formulaic rules in priority order.
        let rule_count = self.rules.len();
        for idx in 0..rule_count {
            if let Some(limit) = self.max_rules_per_event {
                if fired_rule_count >= limit {
                    break;
                }
            }

            let rule = &self.rules[idx].rule;
            if !rule.enabled {
                continue;
            }
            if let Some(rule_game) = &rule.game {
                if rule_game != "*" && rule_game != "generic" && rule_game != &event.game {
                    continue;
                }
            }
            if !rule.event_kinds.is_empty() && !rule.event_kinds.iter().any(|k| k == &event.kind) {
                continue;
            }

            let state = self
                .state_store
                .get(&event.game)
                .expect("state just inserted");

            // Mode gate check: all required modes must be active.
            if !rule.required_modes.is_empty()
                && !rule.required_modes.iter().all(|m| state.is_mode_active(m))
            {
                continue;
            }

            // Condition evaluation (always runs before cooldown/dedup so RisingEdge latches
            // stay synchronized with ground-truth signal transitions even during cooldowns).
            let mut newly_crossed_levels: Vec<(String, String, usize)> = Vec::new();
            let mut all_passed = true;
            for cond in &rule.conditions {
                if !eval_condition(
                    cond,
                    rule,
                    event,
                    state,
                    &self.named_pools,
                    &mut self.fired_threshold_levels,
                    &mut newly_crossed_levels,
                    &mut self.edge_states,
                ) {
                    all_passed = false;
                    break;
                }
            }
            if !all_passed {
                continue;
            }

            // Cooldown checks (per-rule and optional shared cooldown group).
            if rule.cooldown_secs > 0.0 {
                let key = (rule.id.clone(), event.game.clone());
                if let Some(&last) = self.rule_last_fire.get(&key) {
                    if event.t - last < rule.cooldown_secs - 1e-9 {
                        continue;
                    }
                }
            }
            if let Some(group) = &rule.cooldown_group {
                if rule.group_cooldown_secs > 0.0 {
                    let gkey = (group.clone(), event.game.clone());
                    if let Some(&last) = self.group_last_fire.get(&gkey) {
                        if event.t - last < rule.group_cooldown_secs - 1e-9 {
                            continue;
                        }
                    }
                }
            }

            // Dedup pre-check (does not mutate state until rule actually fires).
            if self.is_dedup_blocked(rule, event, state) {
                continue;
            }

            // Probability check.
            let prob = rule.probability.clamp(0.0, 1.0);
            if prob <= 0.0 || (prob < 1.0 && self.rng.next_f64() >= prob) {
                continue;
            }

            // Rule fired! Commit threshold levels, mode mutations, cooldowns, and dedup tokens.
            for lvl_key in newly_crossed_levels {
                self.fired_threshold_levels.insert(lvl_key);
            }
            let rule_id = rule.id.clone();
            let priority = rule.priority;
            let exclusive = rule.exclusive;
            let cooldown_group = rule.cooldown_group.clone();
            let dedup = rule.dedup.clone();
            let actions = rule.actions.clone();
            let activates_modes = rule.activates_modes.clone();
            let deactivates_modes = rule.deactivates_modes.clone();

            if !activates_modes.is_empty() || !deactivates_modes.is_empty() {
                if let Some(st_mut) = self.state_store.get_mut(&event.game) {
                    for m in &activates_modes {
                        st_mut.set_mode(m.clone(), true);
                    }
                    for m in &deactivates_modes {
                        st_mut.set_mode(m.clone(), false);
                    }
                }
            }

            self.rule_last_fire
                .insert((rule_id.clone(), event.game.clone()), event.t);
            if let Some(group) = cooldown_group {
                self.group_last_fire
                    .insert((group, event.game.clone()), event.t);
            }
            self.record_dedup(&rule_id, &dedup, event);

            // Expand actions with template interpolation & weighted sampling.
            let state = self
                .state_store
                .get(&event.game)
                .expect("state exists");
            for tmpl in &actions {
                expand_action_template(
                    tmpl,
                    &rule_id,
                    priority,
                    event,
                    state,
                    &mut self.named_pools,
                    &mut self.rng,
                    &mut emitted,
                );
            }

            if !actions.is_empty() {
                fired_rule_count += 1;
            }
            if exclusive {
                break;
            }
        }

        // Evaluate deterministic fixed danmaku & voice tracks if event carries a story anchor.
        if let (Some(story_id), Some(line_index)) = (
            event.field("story_id").and_then(FieldValue::as_str),
            event.field("line_index").and_then(FieldValue::as_u32),
        ) {
            self.process_story_anchor(event, story_id, line_index, &mut emitted);
        }

        emitted.sort_by(|a, b| {
            a.delay_secs
                .total_cmp(&b.delay_secs)
                .then_with(|| b.priority.cmp(&a.priority))
        });
        emitted
    }

    fn process_story_anchor(
        &mut self,
        event: &Event,
        story_id: &str,
        line_index: u32,
        out: &mut Vec<ScheduledAction>,
    ) {
        let exact_key = AnchorKey {
            game: event.game.clone(),
            story_id: story_id.to_owned(),
            line_index,
        };
        let generic_key = AnchorKey {
            game: "generic".to_owned(),
            story_id: story_id.to_owned(),
            line_index,
        };

        // Dedup by concrete event game + anchor so repeated OCR frames on the same line do not replay.
        if !self.fired_anchors.insert(exact_key.clone()) {
            return;
        }

        for lookup in [&exact_key, &generic_key] {
            if self.fixed_danmaku_enabled {
                if let Some(entries) = self.fixed_danmaku.get(lookup) {
                    for entry in entries {
                        let delay = entry.offset_secs.max(0.0);
                        out.push(ScheduledAction {
                            rule_id: format!("fixed:{}:{}", entry.story_id, entry.line_index),
                            priority: 0,
                            delay_secs: delay,
                            fire_at: event.t + delay,
                            action: ResolvedAction::Danmaku(DanmakuAction {
                                text: entry.text.clone(),
                                mode: entry.mode,
                                color: entry.color,
                                font_size: entry.font_size,
                                delay_secs: delay,
                                duration_secs: None,
                            }),
                        });
                    }
                }
            }

            if self.voice_enabled {
                if let Some(voices) = self.voice_lines.get(lookup) {
                    for voice in voices {
                        let delay = voice.offset_secs.max(0.0);
                        out.push(ScheduledAction {
                            rule_id: format!("voice:{}:{}", voice.story_id, voice.line_index),
                            priority: 10,
                            delay_secs: delay,
                            fire_at: event.t + delay,
                            action: ResolvedAction::Audio(AudioAction {
                                track: AudioTrackKind::Voice,
                                asset: voice.asset.clone(),
                                volume_db: voice.volume_db,
                                delay_secs: delay,
                                looping: false,
                                duck_bgm_db: voice.duck_bgm_db,
                            }),
                        });
                    }
                }
            }

            if exact_key.game == generic_key.game {
                break;
            }
        }
    }

    fn is_dedup_blocked(&self, rule: &TriggerRule, event: &Event, state: &GameState) -> bool {
        match &rule.dedup {
            DedupPolicy::None => false,
            DedupPolicy::OncePerSession => self
                .dedup_once_session
                .contains(&(rule.id.clone(), event.game.clone())),
            DedupPolicy::OncePerKey { field } => {
                let key_val = resolve_field_value(field, ValueSource::EventOrState, event, state)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                self.dedup_once_key
                    .contains(&(rule.id.clone(), event.game.clone(), key_val))
            }
            DedupPolicy::Window { secs, key_field } => {
                let key_val = key_field
                    .as_deref()
                    .and_then(|f| resolve_field_value(f, ValueSource::EventOrState, event, state))
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                if let Some(&last) =
                    self.dedup_window
                        .get(&(rule.id.clone(), event.game.clone(), key_val))
                {
                    event.t - last < *secs - 1e-9
                } else {
                    false
                }
            }
        }
    }

    fn record_dedup(&mut self, rule_id: &str, dedup: &DedupPolicy, event: &Event) {
        let state = self
            .state_store
            .get(&event.game)
            .expect("state exists");
        match dedup {
            DedupPolicy::None => {}
            DedupPolicy::OncePerSession => {
                self.dedup_once_session
                    .insert((rule_id.to_owned(), event.game.clone()));
            }
            DedupPolicy::OncePerKey { field } => {
                let key_val = resolve_field_value(field, ValueSource::EventOrState, event, state)
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                self.dedup_once_key
                    .insert((rule_id.to_owned(), event.game.clone(), key_val));
            }
            DedupPolicy::Window { key_field, .. } => {
                let key_val = key_field
                    .as_deref()
                    .and_then(|f| resolve_field_value(f, ValueSource::EventOrState, event, state))
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                self.dedup_window
                    .insert((rule_id.to_owned(), event.game.clone(), key_val), event.t);
            }
        }
    }
}

fn resolve_field_value(
    field: &str,
    source: ValueSource,
    event: &Event,
    state: &GameState,
) -> Option<FieldValue> {
    match source {
        ValueSource::Event => event.field(field).cloned(),
        ValueSource::State => state.get(field),
        ValueSource::PrevState => state.get_prev(field).cloned(),
        ValueSource::EventOrState => event
            .field(field)
            .cloned()
            .or_else(|| state.get(field)),
    }
}

fn eval_condition(
    cond: &Condition,
    rule: &TriggerRule,
    event: &Event,
    state: &GameState,
    named_pools: &NamedPoolStore,
    fired_levels: &mut HashSet<(String, String, usize)>,
    pending_levels: &mut Vec<(String, String, usize)>,
    edge_states: &mut HashMap<(String, String, String), bool>,
) -> bool {
    match cond {
        Condition::EventKind { kind } => event.kind == *kind,
        Condition::EventKindIn { kinds } => kinds.iter().any(|k| k == &event.kind),
        Condition::Field {
            field,
            source,
            op,
            value,
        } => {
            let actual = resolve_field_value(field, *source, event, state);
            eval_compare(&actual, *op, value)
        }
        Condition::FieldDelta {
            field,
            min_delta,
            max_delta,
        } => {
            if !state.was_updated_by_last(field) {
                return false;
            }
            let Some(cur) = state.get(field).and_then(|v| v.as_f64()) else {
                return false;
            };
            let Some(prev) = state.get_prev(field).and_then(FieldValue::as_f64) else {
                return false;
            };
            let delta = cur - prev;
            if let Some(lo) = min_delta {
                if delta < *lo - 1e-9 {
                    return false;
                }
            }
            if let Some(hi) = max_delta {
                if delta > *hi + 1e-9 {
                    return false;
                }
            }
            true
        }
        Condition::ThresholdCrossed {
            field,
            direction,
            threshold,
        } => {
            if !state.was_updated_by_last(field) {
                return false;
            }
            let Some(cur) = state.get(field).and_then(|v| v.as_f64()) else {
                return false;
            };
            let prev = state.get_prev(field).and_then(FieldValue::as_f64);
            match prev {
                None => {
                    if rule.seed_on_first_feed {
                        false
                    } else {
                        match direction {
                            CrossDirection::Above => cur >= *threshold,
                            CrossDirection::Below => cur <= *threshold,
                        }
                    }
                }
                Some(p) => match direction {
                    CrossDirection::Above => p < *threshold && cur >= *threshold,
                    CrossDirection::Below => p > *threshold && cur <= *threshold,
                },
            }
        }
        Condition::ThresholdLevels {
            field,
            direction,
            levels,
        } => {
            if !state.was_updated_by_last(field) {
                return false;
            }
            let Some(cur) = state.get(field).and_then(|v| v.as_f64()) else {
                return false;
            };

            // Seed-on-first-feed: mark already-satisfied levels as baseline without firing.
            if rule.seed_on_first_feed && !state.was_seeded_before_last(field) {
                for (i, &lvl) in levels.iter().enumerate() {
                    let satisfied = match direction {
                        CrossDirection::Above => cur >= lvl,
                        CrossDirection::Below => cur <= lvl,
                    };
                    if satisfied {
                        fired_levels.insert((rule.id.clone(), event.game.clone(), i));
                    }
                }
                return false;
            }

            let mut matched_any = false;
            for (i, &lvl) in levels.iter().enumerate() {
                let key = (rule.id.clone(), event.game.clone(), i);
                if fired_levels.contains(&key) {
                    continue;
                }
                let satisfied = match direction {
                    CrossDirection::Above => cur >= lvl,
                    CrossDirection::Below => cur <= lvl,
                };
                if satisfied {
                    pending_levels.push(key);
                    matched_any = true;
                }
            }
            matched_any
        }
        Condition::RecentEventCount {
            kind,
            within_secs,
            min_count,
        } => state.count_recent(kind, *within_secs, event.t) >= *min_count,
        Condition::RecentFieldCount {
            kind,
            field,
            op,
            value,
            within_secs,
            min_count,
        } => {
            let mut count = 0usize;
            for rec in state.history().iter().rev() {
                if event.t - rec.t > *within_secs + 1e-9 {
                    break;
                }
                if let Some(k) = kind {
                    if &rec.kind != k {
                        continue;
                    }
                }
                let actual = rec.fields.get(field).cloned();
                if eval_compare(&actual, *op, value) {
                    count += 1;
                    if count >= *min_count {
                        return true;
                    }
                }
            }
            count >= *min_count
        }
        Condition::ConsecutiveEvents {
            kind,
            min_streak,
            break_on,
        } => state.consecutive_count(kind, break_on) >= *min_streak,
        Condition::StoryAnchor {
            story_id,
            line_index,
        } => {
            event.field("story_id").and_then(FieldValue::as_str) == Some(story_id.as_str())
                && event.field("line_index").and_then(FieldValue::as_u32) == Some(*line_index)
        }
        Condition::FieldAge {
            field,
            min_age_secs,
            max_stale_secs,
        } => {
            let Some(since) = state.field_active_since(field) else {
                return false;
            };
            let Some(last) = state.field_last_seen(field) else {
                return false;
            };
            if let Some(min_age) = min_age_secs {
                if event.t - since < *min_age - 1e-9 {
                    return false;
                }
            }
            if let Some(max_stale) = max_stale_secs {
                if event.t - last > *max_stale + 1e-9 {
                    return false;
                }
            }
            true
        }
        Condition::ModeActive { mode } => state.is_mode_active(mode),
        Condition::RisingEdge {
            key,
            condition,
            reset_when,
            require_prior_false,
        } => {
            let latch_key = (rule.id.clone(), event.game.clone(), key.clone());
            if let Some(reset_cond) = reset_when {
                if eval_condition(
                    reset_cond,
                    rule,
                    event,
                    state,
                    named_pools,
                    fired_levels,
                    pending_levels,
                    edge_states,
                ) {
                    edge_states.insert(latch_key, false);
                    return false;
                }
                let matched = eval_condition(
                    condition,
                    rule,
                    event,
                    state,
                    named_pools,
                    fired_levels,
                    pending_levels,
                    edge_states,
                );
                if matched {
                    let prev = edge_states.insert(latch_key, true);
                    match prev {
                        Some(true) => false,
                        Some(false) => true,
                        None => !*require_prior_false,
                    }
                } else {
                    false
                }
            } else {
                let matched = eval_condition(
                    condition,
                    rule,
                    event,
                    state,
                    named_pools,
                    fired_levels,
                    pending_levels,
                    edge_states,
                );
                let prev = edge_states.insert(latch_key, matched);
                if matched {
                    match prev {
                        Some(true) => false,
                        Some(false) => true,
                        None => !*require_prior_false,
                    }
                } else {
                    false
                }
            }
        }
        Condition::FieldHasPool {
            field,
            source,
            pool_namespace,
            max_stale_secs,
        } => eval_field_has_pool(
            field,
            *source,
            pool_namespace,
            *max_stale_secs,
            event,
            state,
            named_pools,
        ),
        Condition::All { conditions } => conditions.iter().all(|c| {
            eval_condition(
                c,
                rule,
                event,
                state,
                named_pools,
                fired_levels,
                pending_levels,
                edge_states,
            )
        }),
        Condition::Any { conditions } => conditions.iter().any(|c| {
            eval_condition(
                c,
                rule,
                event,
                state,
                named_pools,
                fired_levels,
                pending_levels,
                edge_states,
            )
        }),
        Condition::Not { condition } => !eval_condition(
            condition,
            rule,
            event,
            state,
            named_pools,
            fired_levels,
            pending_levels,
            edge_states,
        ),
    }
}

fn eval_compare(actual: &Option<FieldValue>, op: CompareOp, value: &FieldValue) -> bool {
    match op {
        CompareOp::Exists => actual.as_ref().is_some_and(|v| !v.is_null()),
        CompareOp::Eq => actual.as_ref().is_some_and(|a| a.value_eq(value)),
        CompareOp::Ne => actual.as_ref().is_none_or(|a| !a.value_eq(value)),
        CompareOp::Lt => compare_num(actual, value, |a, b| a < b),
        CompareOp::Le => compare_num(actual, value, |a, b| a <= b),
        CompareOp::Gt => compare_num(actual, value, |a, b| a > b),
        CompareOp::Ge => compare_num(actual, value, |a, b| a >= b),
        CompareOp::Contains => match (actual, value) {
            (Some(FieldValue::String(hay)), FieldValue::String(needle)) => {
                hay.contains(needle.as_str())
            }
            (Some(FieldValue::List(items)), needle) => {
                items.iter().any(|item| item.value_eq(needle))
            }
            _ => false,
        },
        CompareOp::ContainsAny => match (actual, value) {
            (Some(FieldValue::String(hay)), FieldValue::List(needles)) => {
                let hay_lower = hay.to_lowercase();
                needles.iter().any(|n| match n {
                    FieldValue::String(s) if !s.is_empty() => {
                        hay_lower.contains(&s.to_lowercase())
                    }
                    _ => false,
                })
            }
            (Some(FieldValue::String(hay)), FieldValue::String(needle)) if !needle.is_empty() => {
                hay.to_lowercase().contains(&needle.to_lowercase())
            }
            (Some(FieldValue::List(items)), FieldValue::List(needles)) => needles
                .iter()
                .any(|n| items.iter().any(|item| item.value_eq(n))),
            _ => false,
        },
        CompareOp::ContainsAll => match (actual, value) {
            (Some(FieldValue::String(hay)), FieldValue::List(needles)) if !needles.is_empty() => {
                let hay_lower = hay.to_lowercase();
                needles.iter().all(|n| match n {
                    FieldValue::String(s) if !s.is_empty() => {
                        hay_lower.contains(&s.to_lowercase())
                    }
                    _ => false,
                })
            }
            (Some(FieldValue::List(items)), FieldValue::List(needles)) if !needles.is_empty() => {
                needles
                    .iter()
                    .all(|n| items.iter().any(|item| item.value_eq(n)))
            }
            _ => false,
        },
        CompareOp::In => eval_set_membership(actual, value, false),
        CompareOp::NotIn => eval_set_membership(actual, value, true),
    }
}

fn eval_set_membership(actual: &Option<FieldValue>, expected: &FieldValue, negate: bool) -> bool {
    let matched = match (actual, expected) {
        (Some(val), FieldValue::List(items)) => items.iter().any(|item| item.value_eq(val)),
        (Some(val), other) => val.value_eq(other),
        (None, _) => false,
    };
    if negate { !matched } else { matched }
}

fn eval_field_has_pool(
    field: &str,
    source: ValueSource,
    pool_namespace: &str,
    max_stale_secs: Option<f64>,
    event: &Event,
    state: &GameState,
    named_pools: &NamedPoolStore,
) -> bool {
    if let Some(max_s) = max_stale_secs {
        if event.field(field).is_none() {
            let Some(last) = state.field_last_seen(field) else {
                return false;
            };
            if event.t - last > max_s + 1e-9 {
                return false;
            }
        }
    }
    let Some(val) = resolve_field_value(field, source, event, state) else {
        return false;
    };
    let Some(key) = val.as_str() else {
        return false;
    };
    !key.is_empty() && named_pools.has_nonempty(pool_namespace, key)
}

fn compare_num(actual: &Option<FieldValue>, expected: &FieldValue, cmp: fn(f64, f64) -> bool) -> bool {
    match (
        actual.as_ref().and_then(FieldValue::as_f64),
        expected.as_f64(),
    ) {
        (Some(a), Some(b)) => cmp(a, b),
        _ => false,
    }
}

fn expand_action_template(
    tmpl: &ActionTemplate,
    rule_id: &str,
    priority: i32,
    event: &Event,
    state: &GameState,
    named_pools: &mut NamedPoolStore,
    rng: &mut SplitMix64,
    out: &mut Vec<ScheduledAction>,
) {
    match tmpl {
        ActionTemplate::Danmaku(d) => {
            let mut action = d.clone();
            action.text = interpolate_template(&action.text, event, state);
            let delay = action.delay_secs.max(0.0);
            out.push(ScheduledAction {
                rule_id: rule_id.to_owned(),
                priority,
                delay_secs: delay,
                fire_at: event.t + delay,
                action: ResolvedAction::Danmaku(action),
            });
        }
        ActionTemplate::DanmakuPool {
            count,
            max_count,
            stagger_secs,
            delay_min_secs,
            delay_max_secs,
            choices,
        } => {
            sample_danmaku_choices(
                choices,
                *count,
                *max_count,
                *stagger_secs,
                *delay_min_secs,
                *delay_max_secs,
                rule_id,
                priority,
                event,
                state,
                None,
                named_pools,
                rng,
                out,
            );
        }
        ActionTemplate::FieldDanmakuPool {
            key_field,
            key_source,
            max_key_stale_secs,
            pool_namespace,
            count,
            max_count,
            stagger_secs,
            delay_min_secs,
            delay_max_secs,
            pools,
            fallback_choices,
        } => {
            let key_fresh = match max_key_stale_secs {
                Some(max_s) if event.field(key_field).is_none() => state
                    .field_last_seen(key_field)
                    .is_some_and(|last| event.t - last <= max_s + 1e-9),
                _ => true,
            };
            let resolved_key: Option<String> = if key_fresh {
                resolve_field_value(key_field, *key_source, event, state)
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .filter(|s| !s.is_empty())
            } else {
                None
            };

            let (chosen_slice, rotation_ctx): (Vec<WeightedDanmaku>, Option<(String, String)>) =
                if let Some(ref k) = resolved_key {
                    if let Some(inline) = pools.get(k).filter(|v| !v.is_empty()) {
                        (inline.clone(), Some((pool_namespace.clone(), k.clone())))
                    } else if let Some(ext) = named_pools.get(pool_namespace, k) {
                        (ext.to_vec(), Some((pool_namespace.clone(), k.clone())))
                    } else {
                        (fallback_choices.clone(), None)
                    }
                } else {
                    (fallback_choices.clone(), None)
                };

            if !chosen_slice.is_empty() {
                sample_danmaku_choices(
                    &chosen_slice,
                    *count,
                    *max_count,
                    *stagger_secs,
                    *delay_min_secs,
                    *delay_max_secs,
                    rule_id,
                    priority,
                    event,
                    state,
                    rotation_ctx.as_ref().map(|(ns, k)| (ns.as_str(), k.as_str())),
                    named_pools,
                    rng,
                    out,
                );
            }
        }
        ActionTemplate::Image(img) => {
            let delay = img.delay_secs.max(0.0);
            out.push(ScheduledAction {
                rule_id: rule_id.to_owned(),
                priority,
                delay_secs: delay,
                fire_at: event.t + delay,
                action: ResolvedAction::Image(img.clone()),
            });
        }
        ActionTemplate::Audio(aud) => {
            let delay = aud.delay_secs.max(0.0);
            out.push(ScheduledAction {
                rule_id: rule_id.to_owned(),
                priority,
                delay_secs: delay,
                fire_at: event.t + delay,
                action: ResolvedAction::Audio(aud.clone()),
            });
        }
        ActionTemplate::CancelPending(cancel) => {
            let delay = cancel.delay_secs.max(0.0);
            out.push(ScheduledAction {
                rule_id: rule_id.to_owned(),
                priority,
                delay_secs: delay,
                fire_at: event.t + delay,
                action: ResolvedAction::CancelPending(cancel.clone()),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sample_danmaku_choices(
    choices: &[WeightedDanmaku],
    count: usize,
    max_count: Option<usize>,
    stagger_secs: f64,
    delay_min_secs: Option<f64>,
    delay_max_secs: Option<f64>,
    rule_id: &str,
    priority: i32,
    event: &Event,
    state: &GameState,
    rotation_ctx: Option<(&str, &str)>,
    named_pools: &mut NamedPoolStore,
    rng: &mut SplitMix64,
    out: &mut Vec<ScheduledAction>,
) {
    // Collect positive-weight candidates; if rotation_ctx is active, prefer non-recent entries first.
    let mut fresh_pool: Vec<(usize, f64)> = Vec::new();
    let mut full_pool: Vec<(usize, f64)> = Vec::new();
    for (i, c) in choices.iter().enumerate() {
        if c.weight > 0.0 {
            full_pool.push((i, c.weight));
            if let Some((ns, key)) = rotation_ctx {
                if !named_pools.is_recently_drawn(ns, key, &c.text) {
                    fresh_pool.push((i, c.weight));
                }
            }
        }
    }

    let desired_count = match max_count {
        Some(hi) if hi > count => {
            let span = hi - count + 1;
            count + ((rng.next_u64() as usize) % span)
        }
        _ => count,
    };
    let mut pool = if rotation_ctx.is_some() && fresh_pool.len() >= desired_count {
        fresh_pool
    } else {
        full_pool
    };
    let picks = desired_count.min(pool.len());

    // Precompute organic delays when `[delay_min_secs, delay_max_secs]` is configured.
    let scattered_delays: Option<Vec<f64>> = delay_max_secs.and_then(|dmax| {
        let dmin = delay_min_secs.unwrap_or(0.0).max(0.0);
        if dmax > dmin && picks > 0 {
            let mut ds: Vec<f64> = (0..picks)
                .map(|_| {
                    let u = rng.next_f64().powf(1.35);
                    let raw = dmin + (dmax - dmin) * u;
                    (raw * 100.0).round() / 100.0
                })
                .collect();
            ds.sort_by(|a, b| a.total_cmp(b));
            Some(ds)
        } else {
            None
        }
    });

    for pick_idx in 0..picks {
        let total_weight: f64 = pool.iter().map(|(_, w)| *w).sum();
        if total_weight <= 0.0 {
            break;
        }
        let mut roll = rng.next_f64() * total_weight;
        let mut chosen_pos = pool.len() - 1;
        for (pos, &(_, w)) in pool.iter().enumerate() {
            if roll < w {
                chosen_pos = pos;
                break;
            }
            roll -= w;
        }
        let (choice_idx, _) = pool.swap_remove(chosen_pos);
        let c = &choices[choice_idx];
        if let Some((ns, key)) = rotation_ctx {
            let hist_cap = choices.len().saturating_sub(1).min(6);
            named_pools.record_draw(ns, key, &c.text, hist_cap);
        }
        let base_delay = match &scattered_delays {
            Some(ds) => ds[pick_idx],
            None => stagger_secs * (pick_idx as f64),
        };
        let delay = (c.delay_secs + base_delay).max(0.0);
        out.push(ScheduledAction {
            rule_id: rule_id.to_owned(),
            priority,
            delay_secs: delay,
            fire_at: event.t + delay,
            action: ResolvedAction::Danmaku(DanmakuAction {
                text: interpolate_template(&c.text, event, state),
                mode: c.mode,
                color: c.color,
                font_size: c.font_size,
                delay_secs: delay,
                duration_secs: c.duration_secs,
            }),
        });
    }
}

/// Replace `{key}` placeholders using `event.fields`, then `GameState`, then `{game}`/`{kind}`.
pub fn interpolate_template(template: &str, event: &Event, state: &GameState) -> String {
    if !template.contains('{') {
        return template.to_owned();
    }
    let mut result = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        result.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('}') {
            let key = &after_open[..close];
            let replaced = if let Some(v) = event.field(key) {
                Some(v.to_string())
            } else if let Some(v) = state.get(key) {
                Some(v.to_string())
            } else if key == "game" {
                Some(event.game.clone())
            } else if key == "kind" {
                Some(event.kind.clone())
            } else {
                None
            };
            match replaced {
                Some(val) => result.push_str(&val),
                None => {
                    result.push('{');
                    result.push_str(key);
                    result.push('}');
                }
            }
            rest = &after_open[close + 1..];
        } else {
            result.push_str(&rest[open..]);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}
