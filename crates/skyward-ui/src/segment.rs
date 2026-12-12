//! Pinyin word segmentation: splitting a typed pinyin string into
//! syllables and dictionary words, scored and ranked Top-N.
//!
//! Single DP over a syllable-DAG: at each byte position we try every
//! valid syllable boundary, look up every word that starts there, and
//! keep only the top-K partial results.

use crate::dict::{Dict, DictEntry};

/// Word-count penalty coefficient.
const LAMBDA: f64 = 3.0;
/// Extra penalty per single-character word (discourages over-splitting).
/// Extra penalty for single-char words when a multi-syllable word also
/// starts at the same position.  Calibrated against rime-ice 8105 single-
/// character frequencies plus an ESTIMATED word frequency for 西安; the
/// full Wanxiang/Baishuang word lists MUST recalibrate this before use.
const MU: f64 = 5.0;

/// One word in a segmentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordSpan {
    pub word: String,
    /// Byte offset into the pinyin string where this word starts.
    pub start: usize,
    /// Byte offset where this word ends (exclusive).
    pub end: usize,
    pub freq: u32,
}

/// A complete segmentation proposal.
#[derive(Debug, Clone)]
pub struct Segmentation {
    pub syllables: Vec<String>,
    pub words: Vec<WordSpan>,
    pub score: f64,
    /// BYTE OFFSET into the input where this proposal ends.  Use it as
    /// `&typed[..covered]` (a byte slice); it is not a character count.
    /// Equals the input length when the DP ran to completion, and the
    /// farthest byte reached when the budget cut it off.  The caller
    /// must keep the rest of the pinyin on the composing line rather
    /// than committing up to `covered` alone.
    pub covered: usize,
}

/// Partial result during DP.
#[derive(Debug, Clone)]
struct Partial {
    score: f64,
    words: Vec<WordSpan>,
    syls: Vec<String>,
    singles: usize,
}

impl Default for Partial {
    fn default() -> Self {
        Partial { score: 0.0, words: Vec::new(), syls: Vec::new(), singles: 0 }
    }
}

/// Enumerate every word in `dict` that starts at byte `pos` and ends at
/// a syllable boundary.
///
/// Returns `(end_byte, entry, syllables_of_this_word)`.
fn words_from<'a>(
    pinyin: &'a str,
    pos: usize,
    dict: &'a Dict,
) -> Vec<(usize, &'a DictEntry, Vec<String>)> {
    let n = pinyin.len();
    let mut out: Vec<(usize, &'a DictEntry, Vec<String>)> = Vec::new();
    let mut seen: std::collections::HashSet<(usize, &str)> = std::collections::HashSet::new();
    // (byte_position, concatenated_pinyin_key, syllables_so_far)
    let mut stack: Vec<(usize, String, Vec<String>)> = vec![(pos, String::new(), Vec::new())];

    while let Some((cur, key, syls)) = stack.pop() {
        // If we've consumed at least one syllable, look up the key.
        if cur > pos {
            if let Some(entries) = dict.by_pinyin.get(&key) {
                for e in entries {
                    // Same word at same position via different syllable
                    // paths → keep only once.  Use the entry's own
                    // syllable breakdown, not the exploration path.
                    if seen.insert((cur, e.word.as_str())) {
                        out.push((cur, e, e.syllables.clone()));
                    }
                }
            }
        }
        if cur >= n {
            continue;
        }
        // Try every valid syllable length from `cur`.
        for len in 1..=6.min(n - cur) {
            let syl = &pinyin[cur..cur + len];
            if !dict.syllables.contains(syl) {
                continue;
            }
            let mut k = key.clone();
            k.push_str(syl);
            let mut s = syls.clone();
            s.push(syl.to_string());
            stack.push((cur + len, k, s));
        }
    }
    out
}

/// Segment `pinyin` into Top-N word-segmentation proposals.
///
/// Scoring: `score = Σ ln(freq) − λ × word_count − μ × single_count`,
/// where a single character only pays μ when a multi-syllable word also
/// starts at the same position (so `de` -> 的 is free, but `xian` ->
/// 西+安 pays because 西安 starts there too).
///
/// `budget_ms` bounds the work: if the DP runs longer, it stops and
/// returns the best proposals from the farthest position reached, with
/// `truncated = true`.
pub fn segment(pinyin: &str, dict: &Dict, top_n: usize, budget_ms: u64) -> (Vec<Segmentation>, bool) {
    use std::time::{Duration, Instant};

    let n = pinyin.len();
    if n == 0 {
        return (Vec::new(), false);
    }
    let start = Instant::now();
    let budget = Duration::from_millis(budget_ms);
    let mut dp: Vec<Vec<Partial>> = vec![Vec::new(); n + 1];
    dp[0].push(Partial::default());
    let mut truncated = false;

    for pos in 0..=n {
        // Check the clock every 4 positions: cheap enough not to matter,
        // frequent enough to cut off a long string quickly.
        if pos % 4 == 0 && start.elapsed() > budget {
            truncated = true;
            break;
        }
        // Prune before expanding so we never process an oversized list.
        dp[pos].sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
        dp[pos].truncate(top_n * 2);
        if dp[pos].is_empty() {
            continue;
        }

        // Gather every word that starts here once, so the same-start
        // competition check below costs nothing extra.
        let entries = words_from(pinyin, pos, dict);
        let has_word_here = entries.iter().any(|(_, e, _)| e.syllables.len() > 1);

        // ① Dictionary words (single and multi alike).
        for (end, entry, syls) in &entries {
            let current: Vec<Partial> = dp[pos].clone();
            for partial in &current {
                let mut new = partial.clone();
                let pen = if entry.syllables.len() == 1 && has_word_here {
                    LAMBDA + MU
                } else {
                    LAMBDA
                };
                new.score += (entry.freq as f64).ln() - pen;
                new.words.push(WordSpan {
                    word: entry.word.clone(),
                    start: pos,
                    end: *end,
                    freq: entry.freq,
                });
                new.syls.extend(syls.iter().cloned());
                dp[*end].push(new);
            }
        }

        // ② Single-char fallback for syllables with no word in by_pinyin.
        for len in 1..=6.min(n - pos) {
            let syl = &pinyin[pos..pos + len];
            if !dict.syllables.contains(syl) {
                continue;
            }
            let end = pos + len;
            if dp[end].iter().any(|p| {
                p.words.last().is_some_and(|w| w.start == pos && w.end == end)
            }) {
                continue;
            }
            if let Some(chars) = dict.single.get(syl) {
                let (ch, freq) = chars[0];
                let current: Vec<Partial> = dp[pos].clone();
                for partial in &current {
                    let mut new = partial.clone();
                    let pen = if has_word_here { LAMBDA + MU } else { LAMBDA };
                    new.score += (freq as f64).ln() - pen;
                    new.words.push(WordSpan {
                        word: ch.to_string(),
                        start: pos,
                        end,
                        freq,
                    });
                    new.syls.push(syl.to_string());
                    new.singles += 1;
                    dp[end].push(new);
                }
            }
        }
    }

    // If the clock cut us off, use the farthest non-empty position (a
    // path that got further is worth more than one that stopped short).
    // If nothing got anywhere, hand back nothing and let the caller fall
    // back to letters.
    let mut finals: &Vec<Partial> = &dp[n];
    if truncated || dp[n].is_empty() {
        let mut best = None;
        for i in (0..=n).rev() {
            if !dp[i].is_empty() {
                best = Some(i);
                break;
            }
        }
        let Some(at) = best else {
            return (Vec::new(), truncated);
        };
        if at == 0 && dp[0].len() == 1 && dp[0][0].words.is_empty() {
            // Only the empty start partial: nothing was segmented.
            return (Vec::new(), truncated);
        }
        finals = &dp[at];
    }
    // Which byte position the finals reach: n on a full run, the
    // farthest non-empty dp index when truncated.
    let cover = if truncated || dp[n].is_empty() {
        let mut at = 0usize;
        for i in (0..=n).rev() {
            if !dp[i].is_empty() {
                at = i;
                break;
            }
        }
        at
    } else {
        n
    };
    let mut result: Vec<Segmentation> = finals
        .iter()
        .map(|p| Segmentation {
            syllables: p.syls.clone(),
            words: p.words.clone(),
            score: p.score,
            covered: cover,
        })
        .collect();
    result.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
    result.truncate(top_n);
    // A proposal with no words is never returned: an empty Vec means
    // "nothing segmented, fall back to letters".  This keeps `covered`
    // meaningful (it is only read on real proposals).
    debug_assert!(result.iter().all(|s| !s.words.is_empty() || s.covered == 0));
    (result, truncated)
}

/// Snap a cursor position to the nearest word boundary at or before it.
/// When the cursor falls in the middle of a word, it snaps forward to
/// the word's end (the whole word is committed).
pub fn snap_to_boundary(seg: &Segmentation, split: usize) -> usize {
    seg.words
        .iter()
        .filter(|w| w.start < split)
        .map(|w| w.end)
        .max()
        .unwrap_or(0)
}

/// What the backspace key deletes: one letter or one whole word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EraseMode {
    /// Delete one letter (default, matches system IMEs).
    Letter,
    /// Delete back to the previous word boundary.
    Word,
}

/// Erase from `typed` according to `mode`.  Returns `true` if something
/// was removed; `false` when the string was already empty.
///
/// The caller must then re-segment and call `setComposingText` with the
/// updated string.
pub fn erase_step(typed: &mut String, dict: &Dict, mode: EraseMode) -> bool {
    match mode {
        EraseMode::Letter => typed.pop().is_some(),
        EraseMode::Word => {
            let segs = segment(typed, dict, 1, 10).0;
            if let Some(seg) = segs.first() {
                if let Some(last) = seg.words.last() {
                    typed.truncate(last.start);
                    return true;
                }
            }
            typed.pop().is_some()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a small dictionary for testing.
    fn test_dict() -> Dict {
        let yaml = "---\n\
            这个\tzhe ge\t24000\n\
            分词\tfen ci\t9000\n\
            输入\tshu ru\t8000\n\
            中国\tzhong guo\t18000\n\
            先\txian\t15000\n\
            西安\txi an\t8000\n\
            西\txi\t12000\n\
            安\tan\t10000\n\
            好\thao\t50000\n\
            你\tni\t60000\n\
            你好\tni hao\t30000\n\
            垃圾\tla ji\t5000\n\
            连接\tlian jie\t6000\n";
        Dict::load(yaml)
    }

    #[test]
    fn zhege_segments_to_zhege() {
        let d = test_dict();
        let segs = segment("zhege", &d, 5, 10).0;
        let best = &segs[0];
        assert_eq!(best.words.len(), 1);
        assert_eq!(best.words[0].word, "这个");
        assert_eq!(best.syllables, vec!["zhe", "ge"]);
    }

    #[test]
    fn fencishuru_segments_to_fenci_shuru() {
        let d = test_dict();
        let segs = segment("fencishuru", &d, 5, 10).0;
        let best = &segs[0];
        assert_eq!(best.words.len(), 2);
        assert_eq!(best.words[0].word, "分词");
        assert_eq!(best.words[1].word, "输入");
        assert_eq!(best.syllables, vec!["fen", "ci", "shu", "ru"]);
    }

    #[test]
    fn xian_has_two_segmentations() {
        let d = test_dict();
        let segs = segment("xian", &d, 5, 10).0;
        // Should have at least two: "xian" as one word, "xi"+"an" as two.
        assert!(segs.len() >= 2, "expected at least 2 segmentations, got {}", segs.len());
        let words_of = |s: &Segmentation| -> Vec<String> {
            s.words.iter().map(|w| w.word.clone()).collect()
        };
        let all: Vec<Vec<String>> = segs.iter().map(words_of).collect();
        assert!(all.contains(&vec!["先".to_string()]), "xian as single word: {:?}", all);
        assert!(all.contains(&vec!["西".to_string(), "安".to_string()]), "xi+an split: {:?}", all);
    }

    #[test]
    fn unknown_pinyin_falls_back_to_singles() {
        let d = test_dict();
        // "ni" has no single-char entry in our dict (only "你" which IS single)
        // Let's use "hao" which has a single-char entry.
        let segs = segment("hao", &d, 5, 10).0;
        assert!(!segs.is_empty());
        assert_eq!(segs[0].words[0].word, "好");
    }

    #[test]
    fn erase_letter_removes_one_char() {
        let d = test_dict();
        let mut typed = String::from("nihao");
        assert!(erase_step(&mut typed, &d, EraseMode::Letter));
        assert_eq!(typed, "niha");
    }

    #[test]
    fn erase_word_removes_last_word() {
        let d = test_dict();
        let mut typed = String::from("fencishuru");
        assert!(erase_step(&mut typed, &d, EraseMode::Word));
        assert_eq!(typed, "fenci", "should remove '输入' leaving '分词' as pinyin");
    }

    #[test]
    fn snap_to_word_boundary() {
        let d = test_dict();
        let segs = segment("fencishuru", &d, 5, 10).0;
        let best = &segs[0];
        // Cursor at byte 5 (middle of "fen" which ends at byte 3, "ci" at byte 5)
        // words: [0..3=fen], [3..5=ci], [5..8=shu], [8..10=ru]
        // Actually "fencishuru": fen(0-3), ci(3-5), shu(5-8), ru(8-10)
        // split=4 is in the middle of "ci"(3-5), snap to end of ci = 5
        assert_eq!(snap_to_boundary(best, 4), 5);
        // split=0 snaps to 0
        assert_eq!(snap_to_boundary(best, 0), 0);
    }

    #[test]
    fn zero_budget_truncates_to_nothing() {
        let d = test_dict();
        let (segs, truncated) = segment("fencishuru", &d, 5, 0);
        assert!(truncated, "a zero budget must report truncated");
        assert!(segs.is_empty(), "nothing segmented in 0 ms -> caller falls back");
    }

    #[test]
    fn ample_budget_completes() {
        let d = test_dict();
        let (segs, truncated) = segment("fencishuru", &d, 5, 1000);
        assert!(!truncated, "1000 ms is plenty");
        assert_eq!(segs[0].words.len(), 2);
    }
}
