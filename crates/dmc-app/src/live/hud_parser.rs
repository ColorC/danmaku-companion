//! Causal HUD numeric field extractor (Rust port of `tools/formulaic/battle_ocr.py::HudStateTracker`).
//!
//! Converts ROI OCR text lines into structured `ocr_hud` event fields consumed by
//! W5a formulaic trigger rules (`enemy_defeated`, `enemy_total`, `enemy_progress`,
//! `life_points`, `deploy_limit`, `redeploy_cd_count`, `dp_cost`, `ingots`, `hope`,
//! `coins`, `stage_round`, `max_damage_wan`, `boss_level`).

use std::collections::{BTreeMap, HashMap};

use dmc_core::FieldValue;

use crate::live::entity_resolver::EntityResolver;

#[derive(Debug, Default)]
pub struct HudStateTracker {
    game: String,
    roi_lines: HashMap<String, Vec<String>>,
    entity_resolver: Option<EntityResolver>,
    last_enemy_defeated: Option<i64>,
    last_enemy_total: Option<i64>,
    last_life: Option<i64>,
    pending_life: Option<(i64, u32)>,
    last_dp: Option<i64>,
    last_deploy_limit: Option<i64>,
    last_coins: Option<i64>,
    last_hope: Option<i64>,
    last_redeploy_cd: Option<i64>,
    last_max_dmg_wan: Option<f64>,
    last_boss_level: Option<i64>,
    last_selected_operator: Option<String>,
    last_stage_code: Option<String>,
}

impl HudStateTracker {
    pub fn new(game: impl Into<String>) -> Self {
        Self {
            game: game.into(),
            ..Self::default()
        }
    }

    pub fn with_entity_resolver(mut self, resolver: Option<EntityResolver>) -> Self {
        self.entity_resolver = resolver;
        self
    }

    pub fn update_roi(&mut self, roi_name: &str, lines: Vec<String>) -> BTreeMap<String, FieldValue> {
        self.roi_lines.insert(roi_name.to_owned(), lines);
        match self.game.as_str() {
            "arknights" => self.extract_arknights(roi_name),
            "starrail" => self.extract_starrail(),
            "endfield" => self.extract_endfield(),
            _ => BTreeMap::new(),
        }
    }

    fn joined(&self, roi: &str) -> String {
        self.roi_lines
            .get(roi)
            .map(|v| v.join(" "))
            .unwrap_or_default()
    }

    fn extract_arknights(&mut self, changed_roi: &str) -> BTreeMap<String, FieldValue> {
        let mut fields = BTreeMap::new();
        let top_joined = self.joined("top_hud");

        // 1. Enemy count & life points (only when `top_hud` updates)
        if changed_roi == "top_hud" {
            if let Some((defeated, total, end_idx)) = find_slash_pair(&top_joined) {
                if (1..=300).contains(&total) && (0..=total).contains(&defeated) {
                    if self.last_enemy_total.is_some_and(|prev| prev != total) {
                        self.last_enemy_defeated = None;
                        self.last_life = None;
                        self.pending_life = None;
                    }
                    let ok_progress = match self.last_enemy_defeated {
                        None => true,
                        Some(prev) => defeated >= prev && (defeated - prev) <= 25,
                    };
                    if ok_progress
                        && (self.last_enemy_defeated != Some(defeated)
                            || self.last_enemy_total != Some(total))
                    {
                        self.last_enemy_defeated = Some(defeated);
                        self.last_enemy_total = Some(total);
                        fields.insert("enemy_defeated".into(), FieldValue::Int(defeated));
                        fields.insert("enemy_total".into(), FieldValue::Int(total));
                        fields.insert("enemy_remaining".into(), FieldValue::Int(total - defeated));
                        let prog = ((defeated as f64 / total as f64) * 10_000.0).round() / 10_000.0;
                        fields.insert("enemy_progress".into(), FieldValue::Float(prog));
                    }
                }

                // 2. Life points: standalone 0..=50 integer right after "X/Y"
                let after_enemy = &top_joined[end_idx..];
                if let Some(cand_life) = find_first_standalone_int(after_enemy, 1, 2) {
                    if (0..=50).contains(&cand_life) {
                        match self.last_life {
                            None => {
                                self.last_life = Some(cand_life);
                                fields.insert("life_points".into(), FieldValue::Int(cand_life));
                            }
                            Some(prev) if cand_life == prev => {
                                self.pending_life = None;
                            }
                            Some(prev) if (0..=5).contains(&(prev - cand_life)) => {
                                if (prev - cand_life) <= 2 {
                                    self.last_life = Some(cand_life);
                                    self.pending_life = None;
                                    fields.insert("life_points".into(), FieldValue::Int(cand_life));
                                } else if self.pending_life.is_some_and(|(v, _)| v == cand_life) {
                                    self.last_life = Some(cand_life);
                                    self.pending_life = None;
                                    fields.insert("life_points".into(), FieldValue::Int(cand_life));
                                } else {
                                    self.pending_life = Some((cand_life, 1));
                                }
                            }
                            Some(prev) if (1..=15).contains(&(cand_life - prev)) => {
                                if self.pending_life.is_some_and(|(v, _)| v == cand_life) {
                                    self.last_life = Some(cand_life);
                                    self.pending_life = None;
                                    fields.insert("life_points".into(), FieldValue::Int(cand_life));
                                } else {
                                    self.pending_life = Some((cand_life, 1));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        let br_joined = self.joined("bottom_right");
        // 3. Deploy limit & DP cost (only when `bottom_right` updates)
        if changed_roi == "bottom_right" {
            if let Some(dep) =
                find_int_after_any_prefix(&br_joined, &["剩余可放置角色", "可部署单位", "可部署"])
            {
                if (0..=20).contains(&dep) && self.last_deploy_limit != Some(dep) {
                    self.last_deploy_limit = Some(dep);
                    fields.insert("deploy_limit".into(), FieldValue::Int(dep));
                }
            }

            // DP cost sits above "剩余可放置角色" (stop before operator card costs below it!).
            if let Some(lines) = self.roi_lines.get("bottom_right") {
                for line in lines {
                    let s = line.trim();
                    if s.contains("剩余可放置") || s.contains("可部署") {
                        break;
                    }
                    if (1..=2).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
                        if let Ok(dp) = s.parse::<i64>() {
                            if (0..=99).contains(&dp)
                                && self.last_dp.map_or(true, |prev| (dp - prev).abs() <= 45)
                            {
                                if self.last_dp != Some(dp) {
                                    self.last_dp = Some(dp);
                                    fields.insert("dp_cost".into(), FieldValue::Int(dp));
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 3b. Redeploy countdown count (decimal numbers 1.0..=95.0 in bottom_bar + bottom_right)
        if changed_roi == "bottom_bar" || changed_roi == "bottom_right" {
            let mut cd_text = self.joined("bottom_bar");
            if !br_joined.is_empty() {
                cd_text.push(' ');
                cd_text.push_str(&br_joined);
            }
            let cd_cnt = count_redeploy_decimals(&cd_text) as i64;
            if self.last_redeploy_cd != Some(cd_cnt) && (cd_cnt > 0 || self.last_redeploy_cd.is_some())
            {
                self.last_redeploy_cd = Some(cd_cnt);
                fields.insert("redeploy_cd_count".into(), FieldValue::Int(cd_cnt));
            }
        }

        // 4. Rogue IS top bar: ingots & hope
        if matches!(changed_roi, "top_left" | "top_hud" | "top_right") {
            let all_top = format!(
                "{} {} {}",
                self.joined("top_left"),
                top_joined,
                self.joined("top_right")
            );
            if let Some(coins) = find_int_after_any_prefix(&all_top, &["源石锭"]) {
                if (0..=9999).contains(&coins) && self.last_coins != Some(coins) {
                    self.last_coins = Some(coins);
                    fields.insert("ingots".into(), FieldValue::Int(coins));
                }
            }
            if let Some(hope) = find_int_after_any_prefix(&all_top, &["希望"]) {
                if (0..=200).contains(&hope) && self.last_hope != Some(hope) {
                    self.last_hope = Some(hope);
                    fields.insert("hope".into(), FieldValue::Int(hope));
                }
            }
        }

        // 5. Runtime entity awareness: selected_operator (from localized operator_panel) & stage_code
        if let Some(resolver) = &self.entity_resolver {
            if changed_roi == "operator_panel" || changed_roi == "center_banner" {
                let panel_lines = self.roi_lines.get(changed_roi).map(Vec::as_slice).unwrap_or(&[]);
                if let Some(op_name) = resolver.match_operator_panel(panel_lines, true) {
                    self.last_selected_operator = Some(op_name.clone());
                    fields.insert("selected_operator".into(), FieldValue::String(op_name));
                } else if changed_roi == "operator_panel" && self.last_selected_operator.take().is_some() {
                    // Panel closed (no operator card in the panel ROI any more): clear immediately so
                    // entity rules stop quoting an operator the player is no longer looking at.
                    fields.insert("selected_operator".into(), FieldValue::Null);
                }
            }
            if matches!(changed_roi, "top_left" | "center_banner" | "top_hud") {
                let lines = self.roi_lines.get(changed_roi).map(Vec::as_slice).unwrap_or(&[]);
                if let Some(stage_code) = resolver.match_stage_code(lines, changed_roi) {
                    if self.last_stage_code.as_deref() != Some(stage_code.as_str()) {
                        self.last_stage_code = Some(stage_code.clone());
                        fields.insert("stage_code".into(), FieldValue::String(stage_code));
                    }
                }
            }
        }

        fields
    }

    fn extract_starrail(&mut self) -> BTreeMap<String, FieldValue> {
        let mut fields = BTreeMap::new();
        let shop_top = format!("{} {}", self.joined("bottom_shop"), self.joined("top_bar"));
        if let Some(c) = find_int_after_any_prefix(&shop_top, &["金币", "货币"]) {
            if (0..=9999).contains(&c) && self.last_coins != Some(c) {
                self.last_coins = Some(c);
                fields.insert("coins".into(), FieldValue::Int(c));
            }
        }
        if let Some(round_str) = find_stage_round(&self.joined("top_bar")) {
            fields.insert("stage_round".into(), FieldValue::String(round_str));
        }

        let right_txt = self.joined("right_panel");
        let peak_wan = find_max_damage_wan(&right_txt);
        if let Some(val) = peak_wan {
            let rounded = (val * 10.0).round() / 10.0;
            if self.last_max_dmg_wan != Some(rounded) {
                self.last_max_dmg_wan = Some(rounded);
                fields.insert("max_damage_wan".into(), FieldValue::Float(rounded));
            }
        }
        fields
    }

    fn extract_endfield(&mut self) -> BTreeMap<String, FieldValue> {
        let mut fields = BTreeMap::new();
        let top_boss = self.joined("top_boss");
        if let Some(lv) = find_level_number(&top_boss) {
            if (1..=300).contains(&lv) && self.last_boss_level != Some(lv) {
                self.last_boss_level = Some(lv);
                fields.insert("boss_level".into(), FieldValue::Int(lv));
            }
        }
        fields
    }
}

/// Find first `a/b` or `a / b` integer pair (1..=3 digits each; accepts OCR `O`/`o` for `0`).
/// Returns `(a, b, byte_end_idx)`.
fn find_slash_pair(s: &str) -> Option<(i64, i64, usize)> {
    let bytes = s.as_bytes();
    let is_num_char = |b: u8| b.is_ascii_digit() || b == b'O' || b == b'o';
    let mut i = 0;
    while i < bytes.len() {
        if is_num_char(bytes[i]) {
            let start = i;
            let prev_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            while i < bytes.len() && is_num_char(bytes[i]) {
                i += 1;
            }
            let a_end = i;
            if prev_ok && (1..=3).contains(&(a_end - start)) {
                let mut j = a_end;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'/' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let b_start = j;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    let b_end = j;
                    let next_ok = b_end == bytes.len() || !bytes[b_end].is_ascii_alphanumeric();
                    if next_ok && (1..=3).contains(&(b_end - b_start)) {
                        let a_str: String = s[start..a_end]
                            .chars()
                            .map(|c| if c == 'O' || c == 'o' { '0' } else { c })
                            .collect();
                        if let (Ok(a), Ok(b)) =
                            (a_str.parse::<i64>(), s[b_start..b_end].parse::<i64>())
                        {
                            return Some((a, b, b_end));
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn find_first_standalone_int(s: &str, min_digits: usize, max_digits: usize) -> Option<i64> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let prev_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let end = i;
            let next_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if prev_ok && next_ok && (min_digits..=max_digits).contains(&(end - start)) {
                if let Ok(v) = s[start..end].parse::<i64>() {
                    return Some(v);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn find_int_after_any_prefix(s: &str, prefixes: &[&str]) -> Option<i64> {
    for prefix in prefixes {
        if let Some(idx) = s.find(prefix) {
            let rest = &s[idx + prefix.len()..];
            let trimmed = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || c == ':' || c == '：' || c == '='
            });
            let digits: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() && digits.len() <= 5 {
                if let Ok(v) = digits.parse::<i64>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn count_redeploy_decimals(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut count = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let prev_ok = start == 0 || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'.');
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let int_len = i - start;
            if prev_ok
                && (1..=2).contains(&int_len)
                && i + 1 < bytes.len()
                && bytes[i] == b'.'
                && bytes[i + 1].is_ascii_digit()
            {
                let end = i + 2;
                let next_ok = end == bytes.len() || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'.');
                if next_ok {
                    if let Ok(val) = s[start..end].parse::<f64>() {
                        if (1.0..=95.0).contains(&val) {
                            count += 1;
                        }
                    }
                }
                i = end;
            }
        } else {
            i += 1;
        }
    }
    count
}

fn find_stage_round(s: &str) -> Option<String> {
    let chars: Vec<char> = s.chars().collect();
    for i in 0..chars.len() {
        if chars[i].is_ascii_digit() && (i == 0 || !chars[i - 1].is_ascii_digit()) {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '-' || chars[j] == '—') {
                j += 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let start2 = j;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                let len2 = j - start2;
                if (1..=2).contains(&len2) {
                    let b: String = chars[start2..j].iter().collect();
                    return Some(format!("{}-{b}", chars[i]));
                }
            }
        }
    }
    None
}

fn find_max_damage_wan(s: &str) -> Option<f64> {
    let mut best: Option<f64> = None;
    for (unit, mult) in [('万', 1.0f64), ('亿', 10_000.0f64)] {
        for (byte_idx, _) in s.match_indices(unit) {
            let before = s[..byte_idx].trim_end();
            let rev: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            let num_str: String = rev.chars().rev().collect();
            if let Ok(v) = num_str.parse::<f64>() {
                let wan = v * mult;
                best = Some(best.map_or(wan, |b| b.max(wan)));
            }
        }
    }
    best
}

fn find_level_number(s: &str) -> Option<i64> {
    let lower = s.to_lowercase();
    let idx = lower.find("lv")?;
    let rest = &lower[idx + 2..];
    let trimmed = rest.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let digits: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if (1..=3).contains(&digits.len()) {
        digits.parse::<i64>().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arknights_battle_and_rogue_hud_fields() {
        let mut tracker = HudStateTracker::new("arknights");
        let f1 = tracker.update_roi("top_hud", vec!["24/45".into(), "3".into()]);
        assert_eq!(f1.get("enemy_defeated"), Some(&FieldValue::Int(24)));
        assert_eq!(f1.get("enemy_total"), Some(&FieldValue::Int(45)));
        assert_eq!(f1.get("life_points"), Some(&FieldValue::Int(3)));

        // Leak 1 HP -> immediate life update
        let f2 = tracker.update_roi("top_hud", vec!["28/45".into(), "2".into()]);
        assert_eq!(f2.get("life_points"), Some(&FieldValue::Int(2)));

        // Deploy limit, DP cost (appears above deploy_limit; trailing operator card costs ignored)
        let f3 = tracker.update_roi(
            "bottom_right",
            vec![
                "C".into(),
                "42".into(),
                "剩余可放置角色：0".into(),
                "20".into(),
                "18.7".into(),
            ],
        );
        assert_eq!(f3.get("deploy_limit"), Some(&FieldValue::Int(0)));
        assert_eq!(f3.get("dp_cost"), Some(&FieldValue::Int(42)));
        assert_eq!(f3.get("redeploy_cd_count"), Some(&FieldValue::Int(1)));

        // Unrelated ROI update must NOT oscillate dp_cost to operator card cost "20"
        let f4 = tracker.update_roi("bottom_bar", vec!["59.2".into(), "30.3".into()]);
        assert_eq!(f4.get("redeploy_cd_count"), Some(&FieldValue::Int(3)));
        assert_eq!(f4.get("dp_cost"), None);

        // OCR confusion "O/41" parses as 0/41 cleanly
        let mut t2 = HudStateTracker::new("arknights");
        let f5 = t2.update_roi("top_hud", vec!["O/41".into(), "10".into()]);
        assert_eq!(f5.get("enemy_defeated"), Some(&FieldValue::Int(0)));
        assert_eq!(f5.get("enemy_total"), Some(&FieldValue::Int(41)));
        assert_eq!(f5.get("life_points"), Some(&FieldValue::Int(10)));
    }

    #[test]
    fn parses_starrail_and_endfield_hud_fields() {
        let mut hsr = HudStateTracker::new("starrail");
        let f1 = hsr.update_roi("right_panel", vec!["167945.9万".into(), "10亿".into()]);
        assert_eq!(f1.get("max_damage_wan"), Some(&FieldValue::Float(167_945.9)));
        let f1b = hsr.update_roi("right_panel", vec!["25亿".into()]);
        assert_eq!(f1b.get("max_damage_wan"), Some(&FieldValue::Float(250_000.0)));
        let f2 = hsr.update_roi("bottom_shop", vec!["金币：58".into()]);
        assert_eq!(f2.get("coins"), Some(&FieldValue::Int(58)));

        let mut ef = HudStateTracker::new("endfield");
        let f3 = ef.update_roi("top_boss", vec!["白垩界卫 Lv.80".into()]);
        assert_eq!(f3.get("boss_level"), Some(&FieldValue::Int(80)));
    }

    #[test]
    fn r2_operator_panel_close_clears_selected_operator_once() {
        let resolver = EntityResolver::from_json_str(
            r#"{"operators": {"麦哲伦": {}, "伊内丝": {}}, "skill_to_operator": {}, "stages": {}}"#,
        )
        .unwrap();
        let mut t = HudStateTracker::new("arknights").with_entity_resolver(Some(resolver));
        let open = t.update_roi(
            "operator_panel",
            vec!["麦哲伦".into(), "LV 90".into(), "攻击 291".into()],
        );
        assert_eq!(open.get("selected_operator"), Some(&FieldValue::String("麦哲伦".into())));

        // Panel closed: the ROI now shows battlefield noise (or nothing) -> cleared to Null at once.
        let closed = t.update_roi("operator_panel", vec!["3/40".into()]);
        assert_eq!(closed.get("selected_operator"), Some(&FieldValue::Null));
        // Only once: further panel-less frames emit nothing for the field.
        assert!(t.update_roi("operator_panel", Vec::new()).get("selected_operator").is_none());
        // A center banner without an operator must not clear anything (it never selected one).
        assert!(t.update_roi("center_banner", vec!["行动开始".into()]).get("selected_operator").is_none());

        // Re-open with another operator works again.
        let reopen = t.update_roi("operator_panel", vec!["伊内丝".into(), "攻击 600".into()]);
        assert_eq!(reopen.get("selected_operator"), Some(&FieldValue::String("伊内丝".into())));
        let closed_empty = t.update_roi("operator_panel", Vec::new());
        assert_eq!(closed_empty.get("selected_operator"), Some(&FieldValue::Null));
    }
}
