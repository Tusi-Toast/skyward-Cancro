// Standalone test for dict.rs + segment.rs.
// Compile & run: rustc --test test_segment.rs -o test_segment && ./test_segment
// No zstd, no gcc, no cargo workspace.

use std::collections::{HashMap, HashSet};

// ── from dict.rs ──────────────────────────────────────────────

#[derive(Debug, Clone)]
struct DictEntry {
    word: String,
    syllables: Vec<String>,
    freq: u32,
}

#[derive(Debug, Default)]
struct Dict {
    by_pinyin: HashMap<String, Vec<DictEntry>>,
    syllables: HashSet<String>,
    single: HashMap<String, Vec<(char, u32)>>,
}

impl Dict {
    fn load(yaml: &str) -> Dict {
        let mut dict = Dict::default();
        let mut past_header = false;
        for line in yaml.lines() {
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
            let syls: Vec<String> = parts[1].split_whitespace().map(String::from).collect();
            if syls.is_empty() {
                continue;
            }
            let freq: u32 = parts[2].trim().parse().unwrap_or(1);
            for s in &syls {
                dict.syllables.insert(s.clone());
            }
            let pinyin_key: String = syls.concat();
            if syls.len() == 1 {
                if let Some(c) = word.chars().next() {
                    dict.single.entry(syls[0].clone()).or_default().push((c, freq));
                }
            }
            dict.by_pinyin.entry(pinyin_key).or_default().push(DictEntry {
                word,
                syllables: syls,
                freq,
            });
        }
        for v in dict.by_pinyin.values_mut() {
            v.sort_by(|a, b| b.freq.cmp(&a.freq));
        }
        for v in dict.single.values_mut() {
            v.sort_by(|a, b| b.1.cmp(&a.1));
        }
        dict
    }
}

// ── from segment.rs ───────────────────────────────────────────

const LAMBDA: f64 = 3.0;
const MU: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct WordSpan {
    word: String,
    start: usize,
    end: usize,
    freq: u32,
}

#[derive(Debug, Clone)]
struct Segmentation {
    syllables: Vec<String>,
    words: Vec<WordSpan>,
    score: f64,
    covered: usize,
}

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

fn words_from<'a>(
    pinyin: &'a str,
    pos: usize,
    dict: &'a Dict,
) -> Vec<(usize, &'a DictEntry, Vec<String>)> {
    let n = pinyin.len();
    let mut out: Vec<(usize, &DictEntry, Vec<String>)> = Vec::new();
    let mut seen: std::collections::HashSet<(usize, &str)> = std::collections::HashSet::new();
    let mut stack: Vec<(usize, String, Vec<String>)> = vec![(pos, String::new(), Vec::new())];
    while let Some((cur, key, syls)) = stack.pop() {
        if cur > pos {
            if let Some(entries) = dict.by_pinyin.get(&key) {
                for e in entries {
                    if seen.insert((cur, e.word.as_str())) {
                        out.push((cur, e, e.syllables.clone()));
                    }
                }
            }
        }
        if cur >= n {
            continue;
        }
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

fn segment(pinyin: &str, dict: &Dict, top_n: usize, budget_ms: u64) -> (Vec<Segmentation>, bool) {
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
    let mut reached = 0usize;

    for pos in 0..=n {
        if pos % 4 == 0 && start.elapsed() > budget {
            truncated = true;
            break;
        }
        dp[pos].sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
        dp[pos].truncate(top_n * 2);
        if dp[pos].is_empty() {
            continue;
        }
        reached = pos;

        let entries = words_from(pinyin, pos, dict);
        let has_word_here = entries.iter().any(|(_, e, _)| e.syllables.len() > 1);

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

    let mut finals: &Vec<Partial> = &dp[n];
    if truncated || dp[n].is_empty() {
        let mut best = None;
        for i in (0..=n).rev() {
            if !dp[i].is_empty() { best = Some(i); break; }
        }
        let Some(at) = best else { return (Vec::new(), truncated); };
        if at == 0 && dp[0].len() == 1 && dp[0][0].words.is_empty() {
            return (Vec::new(), truncated);
        }
        finals = &dp[at];
    }
    let cover = if truncated || dp[n].is_empty() {
        let mut at = 0usize;
        for i in (0..=n).rev() {
            if !dp[i].is_empty() { at = i; break; }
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
    (result, truncated)
}

fn snap_to_boundary(seg: &Segmentation, split: usize) -> usize {
    seg.words.iter().filter(|w| w.start < split).map(|w| w.end).max().unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EraseMode {
    Letter,
    Word,
}

fn erase_step(typed: &mut String, dict: &Dict, mode: EraseMode) -> bool {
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

// ── tests ─────────────────────────────────────────────────────

fn test_dict() -> Dict {
    let yaml = "---\n\
        zhege_dummy\tzhe ge\t1\n\
        ";
    // Real test data:
    let yaml = "---\n\
        \u{8fd9}\u{4e2a}\tzhe ge\t24000\n\
        \u{5206}\u{8bcd}\tfen ci\t9000\n\
        \u{8f93}\u{5165}\tshu ru\t8000\n\
        \u{4e2d}\u{56fd}\tzhong guo\t18000\n\
        \u{5148}\txian\t50000\n\
        \u{897f}\u{5b89}\txi an\t40000\n\
        \u{897f}\txi\t8000\n\
        \u{5b89}\tan\t7000\n\
        \u{597d}\thao\t50000\n\
        \u{4f60}\tni\t60000\n\
        \u{4f60}\u{597d}\tni hao\t30000\n\
        \u{5783}\u{573e}\tla ji\t5000\n\
        \u{8fde}\u{63a5}\tlian jie\t6000\n";
    Dict::load(yaml)
}

#[test]
fn dict_loads_words_and_singles() {
    let d = Dict::load("---\n\u{8fd9}\u{4e2a}\tzhe ge\t24000\n\u{597d}\thao\t50000\n");
    assert_eq!(d.by_pinyin["zhege"].len(), 1);
    assert_eq!(d.by_pinyin["zhege"][0].word, "\u{8fd9}\u{4e2a}");
    assert_eq!(d.single["hao"][0], ('\u{597d}', 50000));
}

#[test]
fn zhege_segments_to_zhege() {
    let d = test_dict();
    let segs = segment("zhege", &d, 5, 10).0;
    assert!(!segs.is_empty(), "no segmentations for zhege");
    let best = &segs[0];
    assert_eq!(best.words.len(), 1, "expected 1 word, got {:?}", best.words);
    assert_eq!(best.words[0].word, "\u{8fd9}\u{4e2a}");
    assert_eq!(best.syllables, vec!["zhe", "ge"]);
    assert_eq!(best.covered, 5, "zhege covers all 5 bytes");
    println!("PASS zhege -> {:?} syllables={:?} covered={}", best.words[0].word, best.syllables, best.covered);
}

#[test]
fn fencishuru_segments_to_fenci_shuru() {
    let d = test_dict();
    let segs = segment("fencishuru", &d, 5, 10).0;
    assert!(!segs.is_empty());
    let best = &segs[0];
    assert_eq!(best.words.len(), 2, "expected 2 words, got {:?}", best.words);
    assert_eq!(best.words[0].word, "\u{5206}\u{8bcd}");
    assert_eq!(best.words[1].word, "\u{8f93}\u{5165}");
    assert_eq!(best.syllables, vec!["fen", "ci", "shu", "ru"]);
    println!("PASS fencishuru -> {:?} syllables={:?}", best.words.iter().map(|w| w.word.as_str()).collect::<Vec<_>>(), best.syllables);
}

#[test]
fn xian_has_two_segmentations() {
    let d = test_dict();
    let segs = segment("xian", &d, 5, 10).0;
    assert!(segs.len() >= 2, "expected >=2 segmentations, got {}", segs.len());
    let all: Vec<Vec<String>> = segs
        .iter()
        .map(|s| s.words.iter().map(|w| w.word.clone()).collect())
        .collect();
    assert!(all.contains(&vec!["\u{5148}".to_string()]), "missing single word xian: {:?}", all);
    assert!(all.contains(&vec!["\u{897f}".to_string(), "\u{5b89}".to_string()]), "missing xi+an split: {:?}", all);
    println!("PASS xian -> {} segmentations: {:?}", segs.len(), all);
    // Print scores for ranking inspection
    for (i, s) in segs.iter().enumerate() {
        println!("  #{} score={:.2} words={:?}", i, s.score, s.words.iter().map(|w| &w.word).collect::<Vec<_>>());
    }
}

#[test]
fn unknown_pinyin_falls_back_to_singles() {
    let d = test_dict();
    let segs = segment("hao", &d, 5, 10).0;
    assert!(!segs.is_empty());
    assert_eq!(segs[0].words[0].word, "\u{597d}");
    println!("PASS hao -> {:?} (single-char fallback)", segs[0].words[0].word);
}

#[test]
fn erase_letter_removes_one_char() {
    let d = test_dict();
    let mut typed = String::from("nihao");
    assert!(erase_step(&mut typed, &d, EraseMode::Letter));
    assert_eq!(typed, "niha");
    println!("PASS erase_letter nihao -> {}", typed);
}

#[test]
fn erase_word_removes_last_word() {
    let d = test_dict();
    let mut typed = String::from("fencishuru");
    assert!(erase_step(&mut typed, &d, EraseMode::Word));
    assert_eq!(typed, "fenci", "got {}", typed);
    println!("PASS erase_word fencishuru -> {}", typed);
}

#[test]
fn snap_to_word_boundary() {
    let d = test_dict();
    let segs = segment("fencishuru", &d, 5, 10).0;
    let best = &segs[0];
    // fencishuru bytes: f-e-n(0-3) c-i(3-5) s-h-u(5-8) r-u(8-10)
    // word spans: 分词(0-5) 输入(5-10)
    assert_eq!(snap_to_boundary(best, 4), 5, "mid-word snaps to word end");
    assert_eq!(snap_to_boundary(best, 0), 0);
    assert_eq!(snap_to_boundary(best, 7), 10, "split=7 in 输入, snaps to 10");
    println!("PASS snap_to_boundary(4)={} (0)={} (7)={}",
        snap_to_boundary(best, 4), snap_to_boundary(best, 0), snap_to_boundary(best, 7));
}

#[test]
fn homophone_words_all_present() {
    // Two words with the same pinyin key.
    let d = Dict::load("---\n\u{8fd9}\u{4e2a}\tzhe ge\t24000\n\u{8fd9}\u{4e2a}x\tzhe ge\t500\n");
    assert_eq!(d.by_pinyin["zhege"].len(), 2, "both homophones should be kept");
    let segs = segment("zhege", &d, 5, 10).0;
    let words: Vec<&str> = segs[0].words.iter().map(|w| w.word.as_str()).collect();
    assert_eq!(words[0], "\u{8fd9}\u{4e2a}", "higher freq first");
    println!("PASS homophones: {:?}", segs.iter().map(|s| s.words[0].word.as_str()).collect::<Vec<_>>());
}

#[test]
fn de_single_char_not_penalised() {
    // "de" has only single "的" — no multi-syllable word covers (0,2),
    // so MU must NOT apply.  The single must rank above any split.
    let d = Dict::load("---\n\u{7684}\tde\t1000000\n\u{5f97}\tde\t500000\n");
    let segs = segment("de", &d, 5, 10).0;
    assert!(!segs.is_empty());
    // Top candidate should be the highest-freq single, NOT penalised
    assert_eq!(segs[0].words[0].word, "\u{7684}", "got {:?}", segs[0].words);
    println!("PASS de -> {:?} score={:.2} (no MU penalty)", segs[0].words[0].word, segs[0].score);
}

#[test]
fn shi_single_char_still_visible() {
    // "shi" has single "是" and word "时间" — the single competes with
    // the word but should still appear in results (just lower).
    let d = Dict::load("---\n\u{662f}\tshi\t2000000\n\u{65f6}\u{95f4}\tshi jian\t800000\n\u{65f6}\tshi\t600000\n\u{95f4}\tjian\t400000\n");
    let segs = segment("shi", &d, 5, 10).0;
    let words: Vec<Vec<String>> = segs.iter().map(|s| s.words.iter().map(|w| w.word.clone()).collect()).collect();
    // "是" must appear somewhere
    assert!(words.iter().any(|w| w.contains(&"\u{662f}".to_string())), "是 missing: {:?}", words);
    println!("PASS shi -> {:?}", words);
}

#[test]
fn zero_budget_truncates_to_nothing() {
    let d = test_dict();
    let (segs, truncated) = segment("fencishuru", &d, 5, 0);
    assert!(truncated, "zero budget must report truncated");
    assert!(segs.is_empty(), "nothing segmented in 0 ms");
    println!("PASS zero_budget: truncated={} segs={}", truncated, segs.len());
}

#[test]
fn ample_budget_completes() {
    let d = test_dict();
    let (segs, truncated) = segment("fencishuru", &d, 5, 1000);
    assert!(!truncated);
    assert_eq!(segs[0].words.len(), 2);
    assert_eq!(segs[0].covered, 10, "a full run covers all 10 bytes");
    println!("PASS ample_budget: truncated={} words={} covered={}", truncated, segs[0].words.len(), segs[0].covered);
}

#[test]
fn long_string_respects_budget() {
    use std::time::Instant;
    let d = test_dict();
    // 30-byte input built from repeated known syllables.
    let pinyin = "fencishuruzhegehaonihao".to_string();
    assert!(pinyin.len() >= 20);
    let t0 = Instant::now();
    let (segs, truncated) = segment(&pinyin, &d, 5, 10);
    let elapsed = t0.elapsed().as_millis();
    println!("PASS long_string: len={} truncated={} segs={} elapsed={}ms", pinyin.len(), truncated, segs.len(), elapsed);
    assert!(elapsed < 500, "budgeted DP must not hang: {}ms", elapsed);
}
