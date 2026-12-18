use pinyin::ToPinyin;

/// Precomputed searchable tokens for Chinese + English + Pinyin matching.
#[derive(Debug, Clone, Default)]
pub struct SearchTokens {
    pub lower: String,
    pub pinyin_full: String,
    pub pinyin_initials: String,
    pub extra_lower: Vec<String>,
}

impl SearchTokens {
    pub fn new(name: &str, keywords: &[String]) -> Self {
        let lower = name.to_lowercase();
        let (pinyin_full, pinyin_initials) = to_pinyin_pair(name);
        let mut extra_lower = Vec::with_capacity(keywords.len() * 2);
        for kw in keywords {
            let l = kw.trim().to_lowercase();
            if !l.is_empty() {
                let (pf, pi) = to_pinyin_pair(kw);
                extra_lower.push(l.clone());
                if !pf.is_empty() && pf != l {
                    extra_lower.push(pf);
                }
                if !pi.is_empty() && pi.len() >= 2 && pi != l {
                    extra_lower.push(pi);
                }
            }
        }
        Self {
            lower,
            pinyin_full,
            pinyin_initials,
            extra_lower,
        }
    }

    /// Computes a match score (`None` if no match). Higher is better.
    ///
    /// Scoring tiers:
    /// - Exact match (name / keyword / initials / full pinyin): 930..=1060
    /// - Prefix match: 800..=920
    /// - Contiguous substring match: 600..=780
    /// - Tight subsequence match (name or initials only, never sprawling full-pinyin): 400..=520
    pub fn score(&self, query: &str) -> Option<i32> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Some(0);
        }

        let mut best: Option<i32> = None;
        let mut consider = |s: i32| {
            best = Some(best.map_or(s, |cur| cur.max(s)));
        };

        // 1. Direct name match
        if self.lower == q {
            consider(1060);
        } else if self.lower.starts_with(&q) {
            consider(920 - (self.lower.chars().count() as i32).min(60));
        } else if let Some(pos) = self.lower.find(&q) {
            let boundary_bonus = if is_word_boundary(&self.lower, pos) {
                45
            } else {
                0
            };
            consider(740 + boundary_bonus - (pos as i32 * 4).min(120));
        }

        // 2. Keyword aliases match (exact keyword like "json" gets near-top score)
        for kw in &self.extra_lower {
            if kw == &q {
                consider(1030);
            } else if kw.starts_with(&q) {
                consider(890 - (kw.chars().count() as i32).min(50));
            } else if let Some(pos) = kw.find(&q) {
                let boundary_bonus = if is_word_boundary(kw, pos) { 30 } else { 0 };
                consider(700 + boundary_bonus - (pos as i32 * 4).min(100));
            }
        }

        // 3. Pinyin initials match (e.g. "wx" -> "微信", "yc" -> "远程桌面", "lp" -> "录屏")
        if !self.pinyin_initials.is_empty() {
            if self.pinyin_initials == q {
                consider(960);
            } else if self.pinyin_initials.starts_with(&q) {
                consider(850 - (self.pinyin_initials.len() as i32).min(45));
            } else if q.len() >= 2
                && let Some(pos) = self.pinyin_initials.find(&q)
            {
                consider(680 - (pos as i32 * 6).min(100));
            }
        }

        // 4. Full pinyin match (e.g. "weixin", "yuancheng", "luping")
        if !self.pinyin_full.is_empty() {
            if self.pinyin_full == q {
                consider(930);
            } else if self.pinyin_full.starts_with(&q) {
                consider(810 - (self.pinyin_full.len() as i32).min(60));
            } else if q.len() >= 3
                && let Some(pos) = self.pinyin_full.find(&q)
            {
                consider(620 - (pos as i32 * 4).min(100));
            }
        }

        // 5. Tight subsequence fuzzy match ONLY on name or initials (prevents false positives
        // like "json" matching "gaojianquanwindowsfanghuoqiang"!)
        drop(consider);
        if best.is_none() && q.chars().count() >= 2 {
            if let Some(s) = tight_subsequence_score(&self.lower, &q) {
                best = Some(430 + s);
            } else if let Some(s) = tight_subsequence_score(&self.pinyin_initials, &q) {
                best = Some(400 + s);
            }
        }

        best
    }
}

fn is_word_boundary(s: &str, byte_pos: usize) -> bool {
    if byte_pos == 0 {
        return true;
    }
    s[..byte_pos]
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_ascii_alphanumeric())
}

fn to_pinyin_pair(text: &str) -> (String, String) {
    let mut full = String::with_capacity(text.len() * 2);
    let mut initials = String::with_capacity(text.len());
    let mut prev_alnum = false;
    for ch in text.chars() {
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
            prev_alnum = false;
        } else if ch.is_ascii_alphanumeric() {
            let lc = ch.to_ascii_lowercase();
            full.push(lc);
            // Keep first letter of each ASCII word in initials too (e.g. "Visual Studio Code" -> "vsc")
            if !prev_alnum {
                initials.push(lc);
            }
            prev_alnum = true;
        } else {
            prev_alnum = false;
        }
    }
    (full, initials)
}

/// Tight subsequence matcher requiring compact character spans so random unrelated names
/// never match short queries. Evaluates every occurrence of `needle`'s first character
/// in `haystack` and keeps the highest-scoring compact match.
fn tight_subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    let n_chars: Vec<char> = needle.chars().collect();
    if n_chars.len() < 2 {
        return None;
    }
    let h_chars: Vec<char> = haystack.chars().collect();
    if h_chars.len() < n_chars.len() {
        return None;
    }

    let first_nc = n_chars[0];
    let max_start = h_chars.len() - n_chars.len();
    let mut best: Option<i32> = None;

    for start in 0..=max_start {
        if h_chars[start] != first_nc {
            continue;
        }
        let mut hi = start + 1;
        let mut last_pos = start;
        let mut total_gaps = 0usize;
        let mut consecutive = 0i32;
        let mut matched = true;

        for &nc in &n_chars[1..] {
            let mut found = None;
            while hi < h_chars.len() {
                if h_chars[hi] == nc {
                    found = Some(hi);
                    hi += 1;
                    break;
                }
                hi += 1;
            }
            let Some(pos) = found else {
                matched = false;
                break;
            };
            let gap = pos.saturating_sub(last_pos + 1);
            if gap == 0 {
                consecutive += 1;
            }
            // Reject huge jumps across unrelated words
            if gap > 4 {
                matched = false;
                break;
            }
            total_gaps += gap;
            last_pos = pos;
        }

        if !matched {
            continue;
        }

        let span = last_pos - start + 1;
        // Span must be compact relative to query length
        if span > n_chars.len() * 2 + 2 || total_gaps > n_chars.len() + 3 {
            continue;
        }

        let score = (n_chars.len() as i32 * 14 + consecutive * 10 - total_gaps as i32 * 6)
            .clamp(1, 90);
        best = Some(best.map_or(score, |cur| cur.max(score)));
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_query_does_not_match_windows_firewall() {
        let fw = SearchTokens::new("高级安全 Windows Defender 防火墙", &[]);
        assert!(
            fw.score("json").is_none(),
            "Windows Firewall must not false-match 'json'"
        );
    }

    #[test]
    fn json_plugin_scores_top_for_json_query() {
        let json_plugin = SearchTokens::new(
            "JSON 编辑器",
            &["json".into(), "格式化".into(), "format".into()],
        );
        let s = json_plugin.score("json").expect("should match");
        assert!(s >= 1000, "exact keyword match should be >= 1000, got {s}");
    }

    #[test]
    fn pinyin_initials_and_english_acronyms_work() {
        let vsc = SearchTokens::new("Visual Studio Code", &["vscode".into()]);
        assert!(vsc.score("vsc").is_some());
        let calc = SearchTokens::new("计算器", &["calc".into()]);
        assert!(calc.score("jsq").unwrap() >= 900);
        assert!(calc.score("jisuanqi").unwrap() >= 900);
    }

    #[test]
    fn tight_subsequence_checks_all_first_char_occurrences() {
        // First 'a' at index 0 is far from 'c', but later 'a' near 'c' forms a tight subsequence.
        assert!(
            tight_subsequence_score("a_very_long_prefix_abc", "ac").is_some(),
            "should not miss later compact occurrence of first char"
        );
        // Should pick the tighter/higher-scoring later match over an earlier gapped match.
        let best = tight_subsequence_score("axb_ab", "ab").expect("should match");
        let gapped_only = tight_subsequence_score("axb", "ab").expect("should match");
        assert!(
            best > gapped_only,
            "expected compact later match ({best}) > gapped earlier match ({gapped_only})"
        );
        // Still rejects sprawling non-compact sequences.
        assert!(tight_subsequence_score("a_______b_______c", "abc").is_none());
    }
}
