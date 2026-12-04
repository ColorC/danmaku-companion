use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Origin of a normalized [`Event`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EventSource {
    MaaFramework,
    MaaCore,
    CaptureOcr,
    VideoIpc,
    LocalIpc,
    Replay,
    Custom(String),
}

impl EventSource {
    pub fn as_str(&self) -> &str {
        match self {
            Self::MaaFramework => "maa_framework",
            Self::MaaCore => "maa_core",
            Self::CaptureOcr => "capture_ocr",
            Self::VideoIpc => "video_ipc",
            Self::LocalIpc => "local_ipc",
            Self::Replay => "replay",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn from_label(label: &str) -> Self {
        match label {
            "maa_framework" => Self::MaaFramework,
            "maa_core" => Self::MaaCore,
            "capture_ocr" => Self::CaptureOcr,
            "video_ipc" => Self::VideoIpc,
            "local_ipc" => Self::LocalIpc,
            "replay" => Self::Replay,
            other => Self::Custom(other.to_owned()),
        }
    }
}

impl Serialize for EventSource {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EventSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_label(&s))
    }
}

/// Dynamically-typed payload field carried by [`Event`] and stored in [`crate::GameState`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<FieldValue>),
}

impl FieldValue {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(v) => Some(*v as f64),
            Self::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Float(v) if v.fract() == 0.0 => Some(*v as i64),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.as_i64().and_then(|v| u32::try_from(v).ok())
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Numeric-aware equality (`Int(3)` equals `Float(3.0)`).
    pub fn value_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Int(a), Self::Float(b)) | (Self::Float(b), Self::Int(a)) => {
                (*a as f64 - *b).abs() <= 1e-9
            }
            (Self::Float(a), Self::Float(b)) => (a - b).abs() <= 1e-9,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::List(a), Self::List(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.value_eq(y))
            }
            _ => false,
        }
    }
}

impl fmt::Display for FieldValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Int(n) => write!(f, "{n}"),
            Self::Float(v) => {
                if (v.fract()).abs() < 1e-9 {
                    write!(f, "{:.0}", v)
                } else {
                    write!(f, "{v:.2}")
                }
            }
            Self::String(s) => f.write_str(s),
            Self::List(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_str("]")
            }
        }
    }
}

impl From<bool> for FieldValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for FieldValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u32> for FieldValue {
    fn from(v: u32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<f64> for FieldValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<&str> for FieldValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<String> for FieldValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

fn default_replay_source() -> EventSource {
    EventSource::Replay
}

/// Unified event passed from signal sources into the state store & trigger engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default = "default_replay_source")]
    pub source: EventSource,
    pub game: String,
    pub kind: String,
    #[serde(default)]
    pub fields: BTreeMap<String, FieldValue>,
    /// Event timestamp in seconds (relative in replay scripts, monotonic in live runs).
    pub t: f64,
}

impl Event {
    pub fn new(
        source: EventSource,
        game: impl Into<String>,
        kind: impl Into<String>,
        t: f64,
    ) -> Self {
        Self {
            source,
            game: game.into(),
            kind: kind.into(),
            fields: BTreeMap::new(),
            t,
        }
    }

    pub fn with_field(mut self, key: impl Into<String>, val: impl Into<FieldValue>) -> Self {
        self.fields.insert(key.into(), val.into());
        self
    }

    pub fn field(&self, key: &str) -> Option<&FieldValue> {
        self.fields.get(key)
    }
}

#[derive(Debug, Error)]
pub enum EventScriptError {
    #[error("failed to read event script '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse JSONL line {line}: {source}")]
    ParseLine {
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("failed to serialize event JSONL: {0}")]
    Serialize(#[from] serde_json::Error),
}

/// Parse a JSONL event script (blank lines and `#`/`//` comment lines are ignored).
pub fn parse_event_jsonl(input: &str) -> Result<Vec<Event>, EventScriptError> {
    let mut events = Vec::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let ev: Event = serde_json::from_str(line).map_err(|source| EventScriptError::ParseLine {
            line: idx + 1,
            source,
        })?;
        events.push(ev);
    }
    Ok(events)
}

/// Load a JSONL event script from disk and sort stably by timestamp `t`.
pub fn load_event_jsonl_file(path: &Path) -> Result<Vec<Event>, EventScriptError> {
    let text = fs::read_to_string(path).map_err(|source| EventScriptError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let mut events = parse_event_jsonl(&text)?;
    events.sort_by(|a, b| a.t.total_cmp(&b.t));
    Ok(events)
}

/// Serialize events as JSONL.
pub fn write_event_jsonl(events: &[Event]) -> Result<String, EventScriptError> {
    let mut out = String::new();
    for ev in events {
        out.push_str(&serde_json::to_string(ev)?);
        out.push('\n');
    }
    Ok(out)
}
