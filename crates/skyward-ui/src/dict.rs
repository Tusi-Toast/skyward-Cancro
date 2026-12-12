//! Loading a pinyin dictionary from Rime `.dict.yaml` format.
//!
//! Each line after the YAML front matter is TAB-separated:
//!
//! ```text
//! 这个	zhe ge	24000
//! ```
//!
//! word → TAB → syllables (space-separated) → TAB → frequency.

use std::collections::{HashMap, HashSet};

/// A single dictionary entry.
#[derive(Debug, Clone)]
pub struct DictEntry {
    pub word: String,
    pub syllables: Vec<String>,
    pub freq: u32,
}

/// The loaded dictionary, indexed for fast lookup.
#[derive(Debug, Default)]
pub struct Dict {
    /// Concatenated pinyin → entries sorted by frequency descending.
    /// Key is syllables joined: `"zhege"`.
    pub by_pinyin: HashMap<String, Vec<DictEntry>>,
    /// All valid syllables (for segmentation).
    pub syllables: HashSet<String>,
    /// Single characters: syllable → (char, freq) sorted by freq descending.
    pub single: HashMap<String, Vec<(char, u32)>>,
}

impl Dict {
    /// Parse a `.dict.yaml` file's text content.
    pub fn load(yaml: &str) -> Dict {
        let mut dict = Dict::default();
        let mut past_header = false;

        for line in yaml.lines() {
            // Skip YAML front matter (--- delimiters) and comments.
            if line.starts_with("---") {
                past_header = true;
                continue;
            }
            if !past_header || line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 {
                continue;
            }
            let word = parts[0].trim().to_string();
            if word.is_empty() {
                continue;
            }
            let syls: Vec<String> = parts[1]
                .split_whitespace()
                .map(String::from)
                .collect();
            if syls.is_empty() {
                continue;
            }
            let freq: u32 = parts[2].trim().parse().unwrap_or(1);

            // Record valid syllables.
            for s in &syls {
                dict.syllables.insert(s.clone());
            }

            let pinyin_key: String = syls.concat();

            if syls.len() == 1 {
                // Single character → also into the single-char table.
                if let Some(c) = word.chars().next() {
                    dict.single
                        .entry(syls[0].clone())
                        .or_default()
                        .push((c, freq));
                }
            }

            dict.by_pinyin
                .entry(pinyin_key)
                .or_default()
                .push(DictEntry {
                    word,
                    syllables: syls,
                    freq,
                });
        }

        // Sort by frequency descending so entries[0] is most common.
        for v in dict.by_pinyin.values_mut() {
            v.sort_by(|a, b| b.freq.cmp(&a.freq));
        }
        for v in dict.single.values_mut() {
            v.sort_by(|a, b| b.1.cmp(&a.1));
        }
        dict
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---\nname: test\n---\n# comment\n这个\tzhe ge\t24000\n中国\tzhong guo\t18000\n好\thao\t50000\n";

    #[test]
    fn loads_words_and_singles() {
        let d = Dict::load(SAMPLE);
        assert_eq!(d.by_pinyin["zhege"].len(), 1);
        assert_eq!(d.by_pinyin["zhege"][0].word, "这个");
        assert_eq!(d.by_pinyin["zhege"][0].syllables, vec!["zhe", "ge"]);
        assert_eq!(d.single["hao"][0], ('好', 50000));
        assert!(d.syllables.contains("zhe"));
        assert!(d.syllables.contains("ge"));
    }

    #[test]
    fn sorts_by_frequency() {
        let d = Dict::load("---\na\tb c\t100\nb\tb c\t900\n");
        assert_eq!(d.by_pinyin["bc"][0].word, "b");
        assert_eq!(d.by_pinyin["bc"][1].word, "a");
    }
}
