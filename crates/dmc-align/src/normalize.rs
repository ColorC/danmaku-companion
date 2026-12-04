use std::collections::HashSet;

/// 判断字符是否保留为有效比对字符（汉字/假名/韩文/字母/数字）。
#[inline]
pub fn is_keep_char(c: char) -> bool {
    if c.is_ascii_alphanumeric() {
        return true;
    }
    let u = c as u32;
    // CJK Unified Ideographs & Extension A, Compatibility Ideographs, Hiragana, Katakana, Hangul
    (0x4E00..=0x9FFF).contains(&u)
        || (0x3400..=0x4DBF).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0x3040..=0x30FF).contains(&u)
        || (0xAC00..=0xD7AF).contains(&u)
}

/// 全角 ASCII 字母数字转半角并转小写。
#[inline]
fn fold_char(c: char) -> char {
    let u = c as u32;
    if (0xFF10..=0xFF19).contains(&u)
        || (0xFF21..=0xFF3A).contains(&u)
        || (0xFF41..=0xFF5A).contains(&u)
    {
        char::from_u32(u - 0xFEE0).unwrap_or(c).to_ascii_lowercase()
    } else {
        c.to_ascii_lowercase()
    }
}

/// 标准化文本：去掉 `{@nickname}` 占位符、空白、标点，只留有效字符并小写化。
pub fn normalize_text(s: &str) -> Vec<char> {
    let cleaned = strip_nickname_placeholder(s);
    cleaned
        .chars()
        .map(fold_char)
        .filter(|&c| is_keep_char(c))
        .collect()
}

/// 将明日方舟脚本里的 `{@nickname}`（以及紧邻的 `Dr.` 变体保留外层语义）移除，
/// 返回移除占位符后的字符串，便于与不同 UP 主自定义博士名做模糊匹配。
pub fn strip_nickname_placeholder(s: &str) -> String {
    s.replace("{@nickname}", "")
        .replace("{@Nickname}", "")
        .replace("{@NICKNAME}", "")
}

/// 标准化弹幕文本用于跨视频近重复去重（保留字母数字汉字，折叠连续重复字符如「哈哈哈哈哈」->「哈哈」）。
pub fn normalize_danmaku_for_dedup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev: Option<char> = None;
    let mut run = 0usize;
    for raw in s.chars() {
        let c = fold_char(raw);
        if !is_keep_char(c) {
            continue;
        }
        if Some(c) == prev {
            run += 1;
            if run <= 2 {
                out.push(c);
            }
        } else {
            prev = Some(c);
            run = 1;
            out.push(c);
        }
    }
    out
}

/// 提取字符 2-gram（短文本长度 <= 2 时退化为 1-gram），去重返回。
pub fn extract_ngrams(chars: &[char]) -> Vec<(char, char)> {
    let mut seen: HashSet<(char, char)> = HashSet::new();
    let mut out = Vec::new();
    if chars.is_empty() {
        return out;
    }
    if chars.len() == 1 {
        let g = (chars[0], '\0');
        out.push(g);
        return out;
    }
    for w in chars.windows(2) {
        let g = (w[0], w[1]);
        if seen.insert(g) {
            out.push(g);
        }
    }
    // 长度 <= 3 的超短台词额外补充 1-gram，避免单字 OCR 误差漏召回
    if chars.len() <= 3 {
        for &c in chars {
            let g = (c, '\0');
            if seen.insert(g) {
                out.push(g);
            }
        }
    }
    out
}
