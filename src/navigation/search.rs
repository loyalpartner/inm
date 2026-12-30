//! Match user-visible metadata locally. Do not include passwords, keychain
//! identifiers, or other provider configuration in the search surface.
use pinyin::ToPinyinMulti;

pub(crate) struct Query {
    literal: String,
    phonetic: String,
}

fn separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | '_' | '\'' | '·')
}

impl Query {
    pub fn new(text: &str) -> Self {
        let literal = text.trim().to_lowercase();
        let phonetic = literal
            .chars()
            .filter(|&c| !separator(c))
            .collect::<String>()
            .replace('ü', "v");
        Self { literal, phonetic }
    }

    pub fn matches(&self, field: &str) -> bool {
        if self.literal.is_empty() {
            return true;
        }
        let lower = field.to_lowercase();
        lower.contains(&self.literal) || self.matches_pinyin(&lower, false)
    }

    // A literal title must still win when another desktop has matching initials.
    pub fn title_rank(&self, lowercase_title: &str) -> u8 {
        if self.literal == lowercase_title {
            0
        } else if self.matches_pinyin(lowercase_title, true) {
            1
        } else {
            2
        }
    }

    fn matches_pinyin(&self, field: &str, whole: bool) -> bool {
        if field.is_ascii() || self.phonetic.is_empty() {
            return false;
        }
        // Each offset represents the part of the query already consumed.
        // Merge equivalent paths instead of expanding all pronunciations
        // of a name containing several polyphonic characters.
        let mut offsets = vec![0];
        let mut next = Vec::new();
        let mut has_pinyin = false;
        for c in field.chars().filter(|&c| !separator(c)) {
            next.clear();
            if !whole {
                next.push(0);
            }
            let mut advance = |syllable: &str| {
                for &offset in &offsets {
                    let remaining = &self.phonetic[offset..];
                    if remaining.starts_with(syllable) {
                        next.push(offset + syllable.len());
                    } else if !whole && syllable.starts_with(remaining) {
                        next.push(self.phonetic.len());
                    }
                }
            };
            advance(c.encode_utf8(&mut [0; 4]));
            if let Some(readings) = c.to_pinyin_multi() {
                has_pinyin = true;
                for p in readings {
                    if p.plain().contains('ü') {
                        advance(&p.plain().replace('ü', "v"));
                    } else {
                        advance(p.plain());
                    }
                    advance(p.first_letter());
                }
            }
            if next.is_empty() {
                return false;
            }
            next.sort_unstable();
            next.dedup();
            if !whole && next.last() == Some(&self.phonetic.len()) {
                return true;
            }
            std::mem::swap(&mut offsets, &mut next);
        }
        has_pinyin && offsets.last() == Some(&self.phonetic.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_initial_mixed_and_partial_pinyin() {
        for needle in [
            "北京",
            "bei京",
            "BeiJing",
            "bei jing",
            "BJ",
            "beij",
            "jing",
            "bjwin11",
            "bei-j-Win11",
        ] {
            assert!(Query::new(needle).matches("北京-Win11"), "{needle}");
        }
        for needle in ["chongqing", "zhongqing", "cq", "zq"] {
            assert!(Query::new(needle).matches("重庆"), "{needle}");
        }
        assert!(Query::new("lvse").matches("绿色"));
        assert!(Query::new("lüse").matches("绿色"));
        assert!(!Query::new("bj").matches("北方机房"));
        assert!(!Query::new("bj").matches("北海"));
    }

    #[test]
    fn ascii_addresses_and_separators_still_match_literally() {
        assert!(Query::new("  ").matches(""));
        assert!(Query::new("DB-1").matches("lab-db-1"));
        assert!(Query::new("[fe80::1]").matches("[FE80::1]:3389"));
        assert!(!Query::new("db1").matches("db-1"));
        assert!(!Query::new("-").matches("北京"));
        assert!(!Query::new("10.10").matches("10.1.0.10"));
        assert_eq!(Query::new("bj").title_rank("bj"), 0);
        assert_eq!(Query::new("bj").title_rank("北京"), 1);
        assert_eq!(Query::new("bj").title_rank("北京开发机"), 2);
    }
}
