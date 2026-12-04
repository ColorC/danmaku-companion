//! Exact and near-duplicate danmaku text normalization, similarity matching,
//! and `" ×N"` badge formatting.

/// Strip a trailing `" ×N"` / `" xN"` merge counter if already present so repeated
/// formatting never stacks badges like `"text ×2 ×3"`.
pub fn strip_count_suffix(raw: &str) -> &str {
    let trimmed = raw.trim_end();
    if let Some(pos) = trimmed.rfind(" ×") {
        let digits = &trimmed[pos + " ×".len()..];
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return trimmed[..pos].trim_end();
        }
    }
    trimmed
}

/// Format a danmaku string with a `" ×N"` suffix whenever `count >= 2`.
pub fn format_merged_text(base_text: &str, count: u32) -> String {
    let base = strip_count_suffix(base_text);
    if count <= 1 {
        base.to_owned()
    } else {
        format!("{base} ×{count}")
    }
}

/// Normalize danmaku text for exact & near-duplicate comparison:
/// - Strips existing `" ×N"` suffix
/// - Converts full-width ASCII to half-width lowercase ASCII
/// - Maps common Traditional Chinese characters to Simplified
/// - Strips trailing short parenthetical/bracket meme tags (e.g. `（bushi）`, `[doge]`, `（`)
///   when a meaningful prefix (>= 4 chars) precedes them
/// - Strips whitespace & punctuation
/// - Collapses runs of >= 3 identical characters (e.g. `哈哈哈` -> `哈哈`, `6666` -> `66`)
pub fn normalize_for_dedup(raw: &str) -> String {
    let base = strip_count_suffix(raw).trim();
    if base.is_empty() {
        return String::new();
    }

    // Step 1: full-width ASCII -> half-width lowercase + Traditional->Simplified
    let mut cleaned: Vec<char> = Vec::with_capacity(base.chars().count());
    for ch in base.chars() {
        if ch.is_whitespace() || ch == '\u{3000}' || ch == '\u{200B}' {
            continue;
        }
        let c = normalize_char(ch);
        cleaned.push(c);
    }

    // Step 2: strip trailing meme annotations like `(bushi)`, `[doge]`, `(无端联想)`, `(`
    strip_trailing_bracket_tags(&mut cleaned);

    // Step 3: drop punctuation/symbols and collapse >= 3 consecutive identical chars
    let mut out = String::with_capacity(cleaned.len() * 3);
    let mut prev: Option<char> = None;
    let mut run_len = 0usize;
    for &ch in &cleaned {
        if is_ignorable_punct(ch) {
            continue;
        }
        if Some(ch) == prev {
            run_len += 1;
            if run_len <= 2 {
                out.push(ch);
            }
        } else {
            prev = Some(ch);
            run_len = 1;
            out.push(ch);
        }
    }

    // Fallback for punctuation-only danmaku (e.g. "???", "……") so they still dedup with each other.
    if out.is_empty() {
        let mut prev_p: Option<char> = None;
        for &ch in &cleaned {
            if Some(ch) != prev_p {
                out.push(ch);
                prev_p = Some(ch);
            }
        }
    }
    out
}

/// Return true if two normalized danmaku keys represent the same or near-identical reaction.
pub fn are_similar(norm_a: &str, norm_b: &str) -> bool {
    if norm_a.is_empty() || norm_b.is_empty() {
        return false;
    }
    if norm_a == norm_b {
        return true;
    }

    let a: Vec<char> = norm_a.chars().collect();
    let b: Vec<char> = norm_b.chars().collect();
    let min_len = a.len().min(b.len());
    let max_len = a.len().max(b.len());

    // Never fuzzy-merge very short reactions (< 4 chars) to avoid merging distinct words.
    if min_len < 4 {
        return false;
    }

    // Do not fuzzy-merge phrases whose embedded numbers differ (e.g. "第1死" vs "第2死").
    let digits_a: String = a.iter().copied().filter(|c| c.is_ascii_digit()).collect();
    let digits_b: String = b.iter().copied().filter(|c| c.is_ascii_digit()).collect();
    if digits_a != digits_b {
        return false;
    }

    let len_ratio = min_len as f32 / max_len as f32;
    if len_ratio < 0.65 {
        return false;
    }

    // Substring containment for substantial phrases (e.g. "战争巨兽已部署" vs "我方战争巨兽已部署",
    // "恐惧来源于火力不足" vs "一切恐惧来源于火力不足", "火力不足恐惧症" vs "火力不足恐惧症犯了").
    if min_len >= 5 && len_ratio >= 0.68 && (norm_a.contains(norm_b) || norm_b.contains(norm_a)) {
        return true;
    }

    let dist = levenshtein_chars(&a, &b);
    let sim = 1.0 - (dist as f32 / max_len as f32);
    if max_len >= 6 {
        sim >= 0.75
    } else {
        // Length 5: allow at most 1 edit (sim >= 0.80)
        min_len >= 5 && dist <= 1
    }
}

fn normalize_char(ch: char) -> char {
    // Full-width ASCII variants (FF01..=FF5E -> 21..=7E)
    let code = ch as u32;
    let half = if (0xFF01..=0xFF5E).contains(&code) {
        char::from_u32(code - 0xFEE0).unwrap_or(ch)
    } else {
        ch
    };
    let lower = half.to_ascii_lowercase();
    trad_to_simp(lower)
}

fn trad_to_simp(ch: char) -> char {
    match ch {
        '戰' => '战',
        '爭' => '争',
        '獸' => '兽',
        '說' => '说',
        '這' => '这',
        '個' => '个',
        '們' => '们',
        '嗎' => '吗',
        '麼' => '么',
        '來' => '来',
        '為' => '为',
        '發' => '发',
        '擊' => '击',
        '無' => '无',
        '時' => '时',
        '點' => '点',
        '會' => '会',
        '對' => '对',
        '開' => '开',
        '關' => '关',
        '裡' | '裏' => '里',
        '學' => '学',
        '國' => '国',
        '機' => '机',
        '氣' => '气',
        '進' => '进',
        '過' => '过',
        '還' => '还',
        '沒' => '没',
        '動' => '动',
        '實' => '实',
        '體' => '体',
        '見' => '见',
        '聽' => '听',
        '寫' => '写',
        '讀' => '读',
        '問' => '问',
        '題' => '题',
        '聲' => '声',
        '應' => '应',
        '該' => '该',
        '樣' => '样',
        '頭' => '头',
        '難' => '难',
        '龍' => '龙',
        '劍' => '剑',
        '彈' => '弹',
        '號' => '号',
        '總' => '总',
        '終' => '终',
        '與' => '与',
        '車' => '车',
        '砲' => '炮',
        '飛' => '飞',
        '艇' => '艇',
        '艦' => '舰',
        '裝' => '装',
        '傳' => '传',
        '萬' => '万',
        '歲' => '岁',
        '經' => '经',
        '網' => '网',
        '腦' => '脑',
        _ => ch,
    }
}

fn strip_trailing_bracket_tags(chars: &mut Vec<char>) {
    loop {
        // Strip unclosed trailing open brackets like "超时空自爆卡车("
        if let Some(&last) = chars.last() {
            if matches!(last, '(' | '[' | '【' | '（') && chars.len() > 4 {
                chars.pop();
                continue;
            }
        }
        // Strip closed trailing bracketed annotation if prefix >= 4 chars and tag <= 8 chars
        let Some(&last) = chars.last() else {
            break;
        };
        let open = match last {
            ')' => '(',
            ']' => '[',
            '】' => '【',
            '）' => '（',
            _ => break,
        };
        if let Some(open_pos) = chars.iter().rposition(|&c| c == open) {
            let tag_inner_len = chars.len().saturating_sub(open_pos + 2);
            if open_pos >= 4 && tag_inner_len <= 8 {
                chars.truncate(open_pos);
                continue;
            }
        }
        break;
    }
}

fn is_ignorable_punct(ch: char) -> bool {
    matches!(
        ch,
        '!' | '?'
            | '.'
            | ','
            | ':'
            | ';'
            | '~'
            | '-'
            | '_'
            | '/'
            | '\\'
            | '"'
            | '\''
            | '`'
            | '('
            | ')'
            | '['
            | ']'
            | '<'
            | '>'
            | '{'
            | '}'
            | '。'
            | '，'
            | '、'
            | '：'
            | '；'
            | '～'
            | '…'
            | '·'
            | '—'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '（'
            | '）'
            | '【'
            | '】'
            | '《'
            | '》'
            | '「'
            | '」'
            | '『'
            | '』'
    )
}

fn levenshtein_chars(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ac) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_spacing_punctuation_trad_and_meme_tags() {
        assert_eq!(
            normalize_for_dedup("火 力 不 足 恐 惧 症 "),
            "火力不足恐惧症"
        );
        assert_eq!(
            normalize_for_dedup("超时空自爆卡车（bushi）"),
            normalize_for_dedup("超时空自爆卡车（")
        );
        assert_eq!(
            normalize_for_dedup("我叫磁力棒！！！"),
            normalize_for_dedup("我叫磁力棒")
        );
        assert_eq!(
            normalize_for_dedup("你说是，那便是（dogo）"),
            normalize_for_dedup("你说是，那便是（无端联想）")
        );
        assert_eq!(
            normalize_for_dedup("我方戰爭巨獸已部署"),
            "我方战争巨兽已部署"
        );
        assert_eq!(
            normalize_for_dedup("哈哈哈哈哈哈"),
            normalize_for_dedup("哈哈哈")
        );
    }

    #[test]
    fn detects_near_duplicates_without_merging_distinct_memes() {
        let pair = |a: &str, b: &str| are_similar(&normalize_for_dedup(a), &normalize_for_dedup(b));

        // Should merge
        assert!(pair("超时空自爆卡车", "超时空自爆卡车（bushi）"));
        assert!(pair("我叫磁力棒", "我叫磁力棒！！！"));
        assert!(pair("你说是，那便是", "你说是，那就是"));
        assert!(pair("一切恐惧源于火力不足", "一切恐惧来源于火力不足"));
        assert!(pair("恐惧来源于火力不足（", "一切恐惧来源于火力不足"));
        assert!(pair("战争巨兽已部署", "我方戰爭巨獸已部署"));
        assert!(pair("巨兽：我没意见", "巨兽表示我没意见"));
        assert!(pair("泰拉最好的飞行员", "全泰拉最好的飞行员"));
        assert!(pair("火 力 不 足 恐 惧 症 ", "火力不足恐惧症犯了"));
        assert!(pair("祖宗发射器！", "“祖宗发射器”！"));

        // Should NOT merge
        assert!(!pair("土豆:我没意见", "巨兽:我没意见"));
        assert!(!pair("伊内丝：我没意见", "巨兽：我没意见"));
        assert!(!pair("萨卡兹最好的飞行员", "泰拉最好的飞行员"));
        assert!(!pair("神风特攻", "神风排骨"));
        assert!(!pair("6", "啊？"));
        assert!(!pair("波音飞弹", "齐柏林！"));
        assert!(!pair("又被带走了第1死", "又被带走了第2死"));
    }

    #[test]
    fn format_merged_text_does_not_stack_suffix() {
        assert_eq!(format_merged_text("超时空自爆卡车", 1), "超时空自爆卡车");
        assert_eq!(format_merged_text("超时空自爆卡车", 3), "超时空自爆卡车 ×3");
        assert_eq!(format_merged_text("超时空自爆卡车 ×2", 4), "超时空自爆卡车 ×4");
    }
}
