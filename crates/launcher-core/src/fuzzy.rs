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
            let l = kw.to_lowercase();
            if !l.is_empty() {
                let (pf, pi) = to_pinyin_pair(kw);
                extra_lower.push(l);
                if !pf.is_empty() && pf != kw.to_lowercase() {
                    extra_lower.push(pf);
                }
                if !pi.is_empty() && pi.len() >= 2 {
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
            consider(1000);
        } else if self.lower.starts_with(&q) {
            consider(860 - (self.lower.len() as i32).min(60));
        } else if let Some(pos) = self.lower.find(&q) {
            consider(720 - (pos as i32 * 4).min(120));
        }

        // 2. Pinyin initials match (e.g. "wx" -> "微信", "yc" -> "远程桌面")
        if !self.pinyin_initials.is_empty() {
            if self.pinyin_initials == q {
                consider(920);
            } else if self.pinyin_initials.starts_with(&q) {
                consider(800 - (self.pinyin_initials.len() as i32).min(40));
            } else if let Some(pos) = self.pinyin_initials.find(&q) {
                consider(660 - (pos as i32 * 4).min(100));
            }
        }

        // 3. Full pinyin match (e.g. "weixin", "yuancheng")
        if !self.pinyin_full.is_empty() {
            if self.pinyin_full == q {
                consider(900);
            } else if self.pinyin_full.starts_with(&q) {
                consider(780 - (self.pinyin_full.len() as i32).min(60));
            } else if let Some(pos) = self.pinyin_full.find(&q) {
                consider(640 - (pos as i32 * 3).min(100));
            }
        }

        // 4. Keyword aliases match
        for kw in &self.extra_lower {
            if kw == &q {
                consider(950);
            } else if kw.starts_with(&q) {
                consider(820 - (kw.len() as i32).min(50));
            } else if let Some(pos) = kw.find(&q) {
                consider(680 - (pos as i32 * 4).min(100));
            }
        }

        // 5. Subsequence fuzzy match on name / pinyin_full
        drop(consider);
        if best.is_none() {
            if let Some(s) = subsequence_score(&self.lower, &q) {
                best = Some(450 + s);
            } else if let Some(s) = subsequence_score(&self.pinyin_full, &q) {
                best = Some(400 + s);
            }
        }

        best
    }
}

fn to_pinyin_pair(text: &str) -> (String, String) {
    let mut full = String::with_capacity(text.len() * 2);
    let mut initials = String::with_capacity(text.len());
    for ch in text.chars() {
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
        } else if ch.is_ascii_alphanumeric() {
            let lc = ch.to_ascii_lowercase();
            full.push(lc);
            initials.push(lc);
        }
    }
    (full, initials)
}

fn subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    let mut hi = haystack.chars();
    let mut matched = 0i32;
    let mut gaps = 0i32;
    for nc in needle.chars() {
        let mut found = false;
        for hc in hi.by_ref() {
            if hc == nc {
                found = true;
                matched += 1;
                break;
            }
            gaps += 1;
        }
        if !found {
            return None;
        }
    }
    Some((matched * 12 - gaps * 2).max(1))
}
