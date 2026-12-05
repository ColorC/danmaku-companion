//! Runtime entity resolver for operator panel & stage code OCR extraction.
//!
//! Mirrors `tools/formulaic/entity_catalog.py::EntityMatcher` so live `dmc live`
//! and offline `battle_ocr.py` produce identical `selected_operator` and `stage_code`
//! state fields.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use serde::Deserialize;

const OPERATOR_PANEL_ANCHORS: &[&str] = &[
    "攻击", "防御", "法抗", "阻挡", "生命", "技能", "特性", "天赋",
    "自动回复", "攻击回复", "受击回复", "手动触发", "自动触发", "攻击范围", "LV", "Lv",
];

const NUMERIC_STAGE_OPENING_OR_SELECT_KEYWORDS: &[&str] = &[
    "OPERATION",
    "开始行动",
    "行动开始",
    "推荐平均等级",
    "敌方情报",
    "附加条件",
    "报酬",
    "代理指挥",
    "关卡",
];

const NUMERIC_STAGE_REJECT_KEYWORDS: &[&str] = &[
    "PAUSE",
    "暂停",
    "特性",
    "天赋",
    "攻击范围",
    "自动回复",
    "攻击回复",
    "受击回复",
    "手动触发",
    "自动触发",
    "剩余可放置",
    "行动结束",
    "MISSION RESULTS",
    "MISSIONRESULTS",
    "任务失败",
    "MISSION FAILED",
    "MISSIONFAILED",
    "行动完成",
    "MISSION ACCOMPLISHED",
    "MISSIONACCOMPLISHED",
];

fn is_valid_stage_code(code: &str) -> bool {
    let s = code.trim();
    if s.chars().count() < 2 {
        return false;
    }
    if s.to_uppercase().starts_with("CC-") && s.chars().count() > 3 {
        return true;
    }
    s.is_ascii() && s.bytes().any(|b| b.is_ascii_alphanumeric())
}

#[derive(Debug, Deserialize)]
struct CatalogFile {
    #[serde(default)]
    operators: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    skill_to_operator: BTreeMap<String, String>,
    #[serde(default)]
    stages: BTreeMap<String, StageCatalogEntry>,
}

#[derive(Debug, Deserialize)]
struct StageCatalogEntry {
    #[serde(default)]
    aliases: Vec<String>,
}

/// Fast in-memory entity lookup table loaded from an entity catalog JSON (`--entity-catalog`)
/// or full `data/entity_pools/arknights_entity_aliases.json`.
#[derive(Debug, Clone, Default)]
pub struct EntityResolver {
    operator_name_set: HashSet<String>,
    operator_names_ge2: Vec<String>,
    operator_names_ge3: Vec<String>,
    skill_to_operator: Vec<(String, String)>,
    stage_codes: HashSet<String>,
    stage_title_to_code: Vec<(String, String)>,
}

impl EntityResolver {
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let parsed: CatalogFile =
            serde_json::from_str(raw).map_err(|e| format!("failed to parse entity catalog JSON: {e}"))?;

        let mut operator_name_set = HashSet::new();
        let mut operator_names_ge2 = Vec::new();
        let mut operator_names_ge3 = Vec::new();
        for name in parsed.operators.keys() {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            operator_name_set.insert(trimmed.to_owned());
            let clen = trimmed.chars().count();
            if clen >= 2 {
                operator_names_ge2.push(trimmed.to_owned());
            }
            if clen >= 3 {
                operator_names_ge3.push(trimmed.to_owned());
            }
        }
        operator_names_ge2.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));
        operator_names_ge3.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));

        let mut skill_to_operator: Vec<(String, String)> = parsed
            .skill_to_operator
            .into_iter()
            .filter(|(sk, op)| !sk.trim().is_empty() && !op.trim().is_empty())
            .collect();
        skill_to_operator.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()).then_with(|| a.0.cmp(&b.0)));

        let mut stage_codes = HashSet::new();
        let mut stage_title_to_code = Vec::new();
        for (code, entry) in parsed.stages {
            if !is_valid_stage_code(&code) {
                continue;
            }
            let up = code.trim().to_uppercase();
            stage_codes.insert(up.clone());
            for alias in entry.aliases {
                let a = alias.trim();
                if !a.is_empty() && !a.is_ascii() && a.chars().count() >= 3 {
                    stage_title_to_code.push((a.to_owned(), up.clone()));
                }
            }
        }
        stage_title_to_code.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));

        Ok(Self {
            operator_name_set,
            operator_names_ge2,
            operator_names_ge3,
            skill_to_operator,
            stage_codes,
            stage_title_to_code,
        })
    }

    pub fn load_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read entity catalog '{}': {e}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn is_empty(&self) -> bool {
        self.operator_name_set.is_empty() && self.stage_codes.is_empty()
    }

    /// Resolve canonical operator name from left-side operator panel OCR lines.
    pub fn match_operator_panel(&self, lines: &[String], require_anchor: bool) -> Option<String> {
        if lines.is_empty() || self.operator_name_set.is_empty() {
            return None;
        }
        let joined = lines.join(" ");
        let has_anchor = OPERATOR_PANEL_ANCHORS.iter().any(|anc| joined.contains(anc));
        if require_anchor && !has_anchor {
            for (skill, op) in &self.skill_to_operator {
                if joined.contains(skill.as_str()) {
                    return Some(op.clone());
                }
            }
            return None;
        }

        let cleaned_lines: Vec<String> = lines
            .iter()
            .map(|ln| {
                ln.chars()
                    .filter(|c| !c.is_whitespace() && !matches!(c, '·' | '•' | ':' | '：' | '[' | ']' | '(' | ')' | '（' | '）'))
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .collect();

        // 1. Exact top-line operator name match (handles 1-char names like "山", "陈", "红", "砾")
        for ln in cleaned_lines.iter().take(6) {
            if self.operator_name_set.contains(ln.as_str()) {
                return Some(ln.clone());
            }
        }

        // 2. Multi-char operator name substring in top lines
        let top_text = cleaned_lines.iter().take(5).cloned().collect::<Vec<_>>().join(" ");
        for name in &self.operator_names_ge2 {
            if top_text.contains(name.as_str()) {
                return Some(name.clone());
            }
        }

        // 3. Unique skill name reverse lookup (e.g. "高效制冷模块" -> "麦哲伦")
        for (skill, op) in &self.skill_to_operator {
            if joined.contains(skill.as_str()) {
                return Some(op.clone());
            }
        }

        // 4. 1-edit tolerance on >=3-char operator names in top short lines
        for ln in cleaned_lines.iter().take(4) {
            let clen = ln.chars().count();
            if (2..=7).contains(&clen)
                && ln.chars().all(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || c.is_ascii_alphanumeric())
            {
                for name in &self.operator_names_ge3 {
                    if levenshtein_le1(ln, name) {
                        return Some(name.clone());
                    }
                }
            }
        }
        None
    }

    /// Resolve official stage code (e.g. `H15-4`, `JT8-3`, `CC-荒废工厂`) from top/center OCR lines.
    ///
    /// Pure numeric-hyphen codes (e.g. `4-10`, `1-7`) are only accepted on opening or stage-select
    /// screens (`center_banner` or unspecified ROI, with opening/stage-select keywords and without
    /// pause/operator-panel/settlement markers).
    pub fn match_stage_code(&self, lines: &[String], roi_name: &str) -> Option<String> {
        if matches!(roi_name, "bottom_bar" | "bottom_right" | "operator_panel")
            || lines.is_empty()
            || self.stage_codes.is_empty()
        {
            return None;
        }
        let joined = lines.join(" ");
        let joined_upper = joined.to_uppercase();
        let allow_numeric_roi = roi_name.is_empty() || roi_name == "center_banner";
        let has_numeric_reject = NUMERIC_STAGE_REJECT_KEYWORDS
            .iter()
            .any(|bad| joined.contains(bad) || joined_upper.contains(bad));
        let has_numeric_open_or_select = NUMERIC_STAGE_OPENING_OR_SELECT_KEYWORDS
            .iter()
            .any(|kw| joined.contains(kw) || joined_upper.contains(kw));

        for token in extract_stage_code_candidates(&joined) {
            if self.stage_codes.contains(&token) {
                let has_alpha = token.bytes().any(|b| b.is_ascii_alphabetic());
                if has_alpha || (allow_numeric_roi && !has_numeric_reject && has_numeric_open_or_select) {
                    return Some(token);
                }
            }
        }

        for (title, code) in &self.stage_title_to_code {
            if joined.contains(title.as_str()) {
                return Some(code.clone());
            }
        }
        None
    }
}

fn extract_stage_code_candidates(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            let raw = &s[start..i];
            if let Some(dash) = raw.find('-') {
                let left = &raw[..dash];
                let right = &raw[dash + 1..];
                if !left.is_empty()
                    && left.len() <= 6
                    && !right.is_empty()
                    && right.len() <= 3
                    && !right.contains('-')
                    && (right.bytes().all(|b| b.is_ascii_digit())
                        || (left.eq_ignore_ascii_case("ISW") && right.bytes().all(|b| b.is_ascii_alphabetic())))
                {
                    out.push(raw.to_uppercase());
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn levenshtein_le1(a: &str, b: &str) -> bool {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    if ac == bc {
        return true;
    }
    if ac.len().abs_diff(bc.len()) > 1 {
        return false;
    }
    if ac.len() == bc.len() {
        return ac.iter().zip(bc.iter()).filter(|(x, y)| x != y).count() == 1;
    }
    let (short, long) = if ac.len() < bc.len() { (&ac, &bc) } else { (&bc, &ac) };
    let (mut i, mut j, mut diffs) = (0usize, 0usize, 0usize);
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
        } else {
            diffs += 1;
            if diffs > 1 {
                return false;
            }
            j += 1;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_JSON: &str = r#"{
        "operators": {
            "麦哲伦": {},
            "山": {},
            "伊内丝": {}
        },
        "skill_to_operator": {
            "高效制冷模块": "麦哲伦",
            "阴影哨兵": "伊内丝"
        },
        "stages": {
            "H15-4": { "aliases": ["H15-4"] },
            "JT8-3": { "aliases": ["JT8-3"] },
            "1-7": { "aliases": ["1-7"] },
            "CC-荒废工厂": { "aliases": ["荒废工厂", "利刃行动"] }
        }
    }"#;

    #[test]
    fn resolves_operator_by_name_fuzzy_and_skill_fallback() {
        let r = EntityResolver::from_json_str(SAMPLE_JSON).unwrap();
        assert_eq!(
            r.match_operator_panel(&["麦哲伦".into(), "LV 90".into(), "攻击 291".into()], true),
            Some("麦哲伦".into())
        );
        // 1-char operator name with panel anchor
        assert_eq!(
            r.match_operator_panel(&["山".into(), "LV 90".into(), "阻挡 2".into()], true),
            Some("山".into())
        );
        // 1-edit OCR typo on 3-char operator name
        assert_eq!(
            r.match_operator_panel(&["麦哲论".into(), "攻击 291".into(), "防御 0".into()], true),
            Some("麦哲伦".into())
        );
        // Skill fallback even when operator name is missed
        assert_eq!(
            r.match_operator_panel(&["高效制冷模块".into(), "手动触发".into()], true),
            Some("麦哲伦".into())
        );
        // Rejects random non-panel text
        assert_eq!(
            r.match_operator_panel(&["山".into(), "随便聊聊".into()], true),
            None
        );
    }

    #[test]
    fn resolves_stage_code_and_rejects_bottom_bar_noise() {
        let r = EntityResolver::from_json_str(SAMPLE_JSON).unwrap();
        assert_eq!(
            r.match_stage_code(&["JT8-3".into(), "PAUSE".into()], "center_banner"),
            Some("JT8-3".into())
        );
        assert_eq!(
            r.match_stage_code(&["1-7".into(), "开始行动".into()], "center_banner"),
            Some("1-7".into())
        );
        // Pure numeric code without stage context is ignored
        assert_eq!(r.match_stage_code(&["1-7".into()], "top_hud"), None);
        // Crisis Contract title maps to canonical CC code
        assert_eq!(
            r.match_stage_code(&["荒废工厂 危机等级30".into()], "top_left"),
            Some("CC-荒废工厂".into())
        );
        // Bottom bar noise ignored
        assert_eq!(
            r.match_stage_code(&["JT8-3".into()], "bottom_bar"),
            None
        );
    }

    #[test]
    fn filters_chinese_faction_stage_codes_and_restricts_numeric_codes_to_opening_or_select() {
        let noisy_json = r#"{
            "operators": {},
            "skill_to_operator": {},
            "stages": {
                "JT8-3": { "aliases": ["JT8-3"] },
                "4-10": { "aliases": ["4-10"] },
                "1-7": { "aliases": ["1-7"] },
                "乌萨斯": { "aliases": ["乌萨斯", "切尔诺伯格"] },
                "维多利亚": { "aliases": ["维多利亚", "小丘郡郊野"] },
                "新手模式": { "aliases": ["新手模式", "AC-TR-1"] },
                "???": { "aliases": ["???"] },
                "CC-荒废工厂": { "aliases": ["CC-荒废工厂", "荒废工厂", "利刃行动"] }
            }
        }"#;
        let r = EntityResolver::from_json_str(noisy_json).unwrap();

        // Negative: Chinese faction codes are stripped at load time
        assert_eq!(
            r.match_stage_code(&["无数次死去也不曾自乌萨斯土地".into()], "center_banner"),
            None
        );
        assert_eq!(
            r.match_stage_code(&["OPERATION 维多利亚 浸血焦土".into()], "center_banner"),
            None
        );
        // Positive: "切尔诺伯格" no longer hijacks "荒废工厂" into "乌萨斯"
        assert_eq!(
            r.match_stage_code(&["OPERATION 切尔诺伯格 荒废工厂".into()], "center_banner"),
            Some("CC-荒废工厂".into())
        );

        // Positive: pure numeric-hyphen codes recognized on opening banner and stage-select screen
        assert_eq!(
            r.match_stage_code(&["OPERATION".into(), "4-10".into(), "灯火将熄".into()], "center_banner"),
            Some("4-10".into())
        );
        assert_eq!(
            r.match_stage_code(
                &["推荐平均等级LV.50".into(), "4-10".into(), "敌方情报".into(), "报酬".into()],
                "center_banner"
            ),
            Some("4-10".into())
        );

        // Negative: Chilchuck skill description + PAUSE mid-battle (BV1kjAUeTELS t=17) must NOT match 4-10
        assert_eq!(
            r.match_stage_code(
                &[
                    "拖回中心区域取消".into(),
                    "特性".into(),
                    "生命".into(),
                    "天赋".into(),
                    "PAUSE".into(),
                    "---暂停中----".into(),
                    "自动触发3秒".into(),
                    "停止攻击，技能结束后随机获得4-10点部署费用".into(),
                ],
                "center_banner"
            ),
            None
        );
        assert_eq!(
            r.match_stage_code(&["4-10".into(), "PAUSE".into()], "center_banner"),
            None
        );
        // Negative: settlement top_left "OPERATION 4-10" and settlement banner rejected
        assert_eq!(
            r.match_stage_code(&["OPERATION 4-10".into()], "top_left"),
            None
        );
        assert_eq!(
            r.match_stage_code(&["OPERATION 4-10".into(), "行动结束".into(), "MISSIONRESULTS".into()], "center_banner"),
            None
        );
    }
}
