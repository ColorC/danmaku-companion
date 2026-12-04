// 弹幕文本归一与相似判断（与 crates/dmc-overlay/src/dedup.rs 同一套规则），以及热度分。
(function () {
  'use strict';
  const DMC = (globalThis.DMC = globalThis.DMC || {});

  const TRAD = {
    '戰': '战', '爭': '争', '獸': '兽', '說': '说', '這': '这', '個': '个', '們': '们', '嗎': '吗',
    '麼': '么', '來': '来', '為': '为', '發': '发', '擊': '击', '無': '无', '時': '时', '點': '点',
    '會': '会', '對': '对', '開': '开', '關': '关', '裡': '里', '裏': '里', '學': '学', '國': '国',
    '機': '机', '氣': '气', '進': '进', '過': '过', '還': '还', '沒': '没', '動': '动', '實': '实',
    '體': '体', '見': '见', '聽': '听', '寫': '写', '讀': '读', '問': '问', '題': '题', '聲': '声',
    '應': '应', '該': '该', '樣': '样', '頭': '头', '難': '难', '龍': '龙', '劍': '剑', '彈': '弹',
    '號': '号', '總': '总', '終': '终', '與': '与', '車': '车', '砲': '炮', '飛': '飞', '艦': '舰',
    '裝': '装', '傳': '传', '萬': '万', '歲': '岁', '經': '经', '網': '网', '腦': '脑',
  };

  // 同 dedup.rs is_ignorable_punct（全角 ASCII 已先转半角）。
  const PUNCT = new Set(Array.from('!?.,:;~-_/\\"\'`()[]<>{}。，、：；～…·—“”‘’（）【】《》「」『』'));

  function stripCountSuffix(raw) {
    const t = String(raw).trimEnd();
    const m = t.match(/^(.*?)\s×(\d+)$/);
    return m ? m[1].trimEnd() : t;
  }

  function formatMerged(text, count) {
    const base = stripCountSuffix(text);
    return count > 1 ? `${base} ×${count}` : base;
  }

  function normalizeChar(ch) {
    const code = ch.codePointAt(0);
    let c = ch;
    if (code >= 0xff01 && code <= 0xff5e) c = String.fromCodePoint(code - 0xfee0);
    c = c.toLowerCase();
    return TRAD[c] || c;
  }

  // 末尾短括号玩梗标签：（bushi）、[doge]、（无端联想）、孤立的「（」（同 dedup.rs strip_trailing_bracket_tags）
  function stripTrailingBracketTags(chars) {
    const openers = { ')': '(', ']': '[', '】': '【', '）': '（' };
    for (;;) {
      const last = chars[chars.length - 1];
      if (last === undefined) return;
      if ((last === '(' || last === '[' || last === '【' || last === '（') && chars.length > 4) {
        chars.pop();
        continue;
      }
      const open = openers[last];
      if (!open) return;
      const openPos = chars.lastIndexOf(open);
      if (openPos < 0) return;
      const innerLen = Math.max(0, chars.length - (openPos + 2));
      if (openPos >= 4 && innerLen <= 8) {
        chars.length = openPos;
        continue;
      }
      return;
    }
  }

  function normalizeForDedup(raw) {
    const base = stripCountSuffix(raw).trim();
    if (!base) return '';
    const cleaned = [];
    for (const ch of base) {
      if (/\s/.test(ch) || ch === '　' || ch === '​') continue;
      cleaned.push(normalizeChar(ch));
    }
    stripTrailingBracketTags(cleaned);
    let out = '';
    let prev = null;
    let run = 0;
    for (const ch of cleaned) {
      if (PUNCT.has(ch)) continue;
      if (ch === prev) {
        run++;
        if (run <= 2) out += ch;
      } else {
        prev = ch;
        run = 1;
        out += ch;
      }
    }
    if (!out) {
      let p = null;
      for (const ch of cleaned) {
        if (ch !== p) { out += ch; p = ch; }
      }
    }
    return out;
  }

  function levenshtein(a, b) {
    const m = a.length, n = b.length;
    let prev = new Array(n + 1);
    let cur = new Array(n + 1);
    for (let j = 0; j <= n; j++) prev[j] = j;
    for (let i = 1; i <= m; i++) {
      cur[0] = i;
      for (let j = 1; j <= n; j++) {
        cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
      }
      [prev, cur] = [cur, prev];
    }
    return prev[n];
  }

  function areSimilar(na, nb) {
    if (!na || !nb) return false;
    if (na === nb) return true;
    const a = Array.from(na), b = Array.from(nb);
    const minLen = Math.min(a.length, b.length), maxLen = Math.max(a.length, b.length);
    if (minLen < 4) return false;
    const digits = (arr) => arr.filter((c) => c >= '0' && c <= '9').join('');
    if (digits(a) !== digits(b)) return false;
    const ratio = minLen / maxLen;
    if (ratio < 0.65) return false;
    if (minLen >= 5 && ratio >= 0.68 && (na.includes(nb) || nb.includes(na))) return true;
    const dist = levenshtein(a, b);
    const sim = 1 - dist / maxLen;
    if (maxLen >= 6) return sim >= 0.75;
    return minLen >= 5 && dist <= 1;
  }

  // 与 dmc-overlay scheduler::compute_heat_score 同式（网页没有规则优先级，priority 取 0）。
  function heatScore(mergedCount, repeatCount, weight) {
    const total = Math.max(repeatCount || 1, mergedCount || 1, 1);
    const repeatScore = ((total - 1) * 18) / (1 + 0.15 * (total - 1)) + Math.max(0, (mergedCount || 1) - 1) * 6;
    const w = Math.min(15, Math.max(1, weight || 0));
    return repeatScore + w * 1.5;
  }

  DMC.normalize = { stripCountSuffix, formatMerged, normalizeForDedup, areSimilar, heatScore, levenshtein };
  if (typeof module === 'object' && module.exports) module.exports = DMC.normalize;
})();
