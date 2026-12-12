//! Pinyin, typed on the screen's keyboard, for the hanzi it says.
//!
//! The table is one line per syllable, the syllable and then the hanzi that
//! read as it, from the most used to the least: `a 啊阿嗄锕`. It holds the
//! 6763 hanzi of GB2312, which is what a screen meets, and a little over
//! twenty kilobytes, which a recovery of this size can spare.

use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Where the table of syllables is.
const TABLE: &str = include_str!("ime_data.txt");

/// Where the table of words is.
const PHRASES: &str = include_str!("ime_phrases.txt");

/// How many hanzi a page of candidates shows.
pub const CANDIDATES_PER_PAGE: usize = 6;

/// What is typed in pinyin, and what can be chosen from it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pinyin {
    /// Whether the keyboard types pinyin, or the letters themselves.
    on: bool,
    /// The letters typed since the last hanzi was chosen and the ones the
    /// last syllable they make began with.
    typed: String,
    /// Which page of the candidates for them is shown.
    page: usize,
}

impl Pinyin {
    /// Whether the keyboard is typing pinyin.
    pub fn on(&self) -> bool {
        self.on
    }

    /// Turn pinyin on or off, dropping what was typed.
    pub fn turn(&mut self, on: bool) {
        self.on = on;
        self.typed.clear();
        self.page = 0;
    }

    /// The letters typed that no hanzi has taken yet.
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// Whether letters are waiting to be made into hanzi.
    pub fn waiting(&self) -> bool {
        !self.typed.is_empty()
    }

    /// Take a letter, the way the keyboard hands one over.
    pub fn letter(&mut self, ch: char) {
        if ch.is_ascii_alphabetic() {
            self.typed.push(ch.to_ascii_lowercase());
            self.page = 0;
        }
    }

    /// Take back the last letter. False where there is none, so the caller
    /// knows the key belongs to the field and not to the pinyin.
    pub fn erase(&mut self) -> bool {
        if self.typed.pop().is_some() {
            self.page = 0;
            return true;
        }
        false
    }

    /// Forget what was typed, once a hanzi or the letters themselves have
    /// gone into the field.
    pub fn clear(&mut self) {
        self.typed.clear();
        self.page = 0;
    }

/// The punting: the longest syllable at the start of what is typed that
/// has hanzi, and where the syllables after it begin. Letters that begin
/// syllables but are not one yet, `b` of `ba`, take the hanzi of every
/// syllable they begin instead: a single letter shows what it can be.
/// Where the letters stray past it, `qww`, the strays are left for the
/// next syllable and `q` still shows what it can be.
fn spelled(&self) -> Option<(String, usize)> {
    let table = table();
    for end in (1..=self.typed.len()).rev() {
        let syllable = &self.typed[..end];
        if let Some(hanzi) = table.get(syllable) {
            return Some((hanzi.to_string(), end));
        }
    }
    for end in (1..=self.typed.len()).rev() {
        let start = &self.typed[..end];
        let mut hanzi = String::new();
        for (key, chars) in table.iter() {
            if key.starts_with(start) {
                hanzi.push_str(chars);
            }
        }
        if !hanzi.is_empty() {
            return Some((hanzi, end));
        }
    }
    None
}

    /// The words and hanzi the typed letters can be, each with how many
    /// letters it takes with it when it is chosen, and how many pages of
    /// them there are: a word takes all the letters of its pinyin, a hanzi
    /// the syllable's.
    pub fn candidates(&self) -> (Vec<(String, usize)>, usize) {
        if self.typed.is_empty() {
            return (Vec::new(), 0);
        }
        let mut out: Vec<(String, usize)> = Vec::new();
        // A word the letters spell out whole or begin: `beifen` 备份 takes
        // all six, `beifenle` takes the word's own six and leaves the rest.
        for (pinyin, word) in phrases() {
            if self.typed.starts_with(pinyin) {
                out.push((word.to_string(), pinyin.len()));
            }
        }
        // A run of letters split into words by the segmenter, so
        // `fencishuru` offers 分词输入 as one choice.  Each takes the
        // bytes it covers; a cut-off run keeps the rest for later.
        let (segs, _cut) = crate::segment::segment(&self.typed, segment_dict(), 5, 10);
        for seg in &segs {
            if seg.covered == 0 {
                continue;
            }
            let text: String = seg.words.iter().map(|w| w.word.as_str()).collect();
            if !text.is_empty() && !out.iter().any(|(w, _)| w == &text) {
                out.push((text, seg.covered));
            }
        }

        // Pinyin initials: `lj` gets 垃圾 (la-ji) — type the first letter of
        // each syllable and the phrase turns up.  Exact matches first, then
        // words whose initials go on past what was typed.
        if self.typed.len() >= 2 {
            for (initials, _, word) in phrase_initials() {
                if *initials == self.typed && !out.iter().any(|(w, _)| w.as_str() == *word) {
                    out.push((word.to_string(), self.typed.len()));
                }
            }
            for (initials, _, word) in phrase_initials() {
                if initials.len() > self.typed.len()
                    && initials.starts_with(&self.typed)
                    && !out.iter().any(|(w, _)| w.as_str() == *word)
                {
                    out.push((word.to_string(), self.typed.len()));
                }
            }
            // Mixed full and abbreviated: `nhao` gets 你好 (n + hao) —
            // some syllables typed whole, others just their first letter.
            for (_, syls, word) in phrase_initials() {
                if !out.iter().any(|(w, _)| w.as_str() == *word)
                    && matches_mixed(&self.typed, syls)
                {
                    out.push((word.to_string(), self.typed.len()));
                }
            }
        }
        // The hanzi of the first syllable: `ni` of `nihao` gives 你泥尼...,
        // the letters after the syllable kept for the next one.
        if let Some((hanzi, end)) = self.spelled() {
            for c in hanzi.chars() {
                out.push((c.to_string(), end));
            }
        }
        // What the letters begin of a longer word: `bei` 备份北京..., the
        // whole word taking all the letters typed so far.
        for (pinyin, word) in phrases() {
            if pinyin.len() > self.typed.len() && pinyin.starts_with(&self.typed) {
                out.push((word.to_string(), self.typed.len()));
            }
        }
        let pages = out.len().div_ceil(CANDIDATES_PER_PAGE).max(1);
        let page = self.page.min(pages - 1);
        let start = page * CANDIDATES_PER_PAGE;
        let end = (start + CANDIDATES_PER_PAGE).min(out.len());
        (out[start..end].to_vec(), pages)
    }

    /// What is typed with its syllables marked off: `bei fen` of `beifen`,
    /// the tail that is not yet a syllable left as it is.
    pub fn segments(&self) -> String {
        let table = table();
        let mut parts: Vec<&str> = Vec::new();
        let mut rest = self.typed.as_str();
        while !rest.is_empty() {
            // The longest syllable at the front of what is left.
            let mut took = 0;
            for end in (1..=rest.len()).rev() {
                if table.contains_key(&rest[..end]) {
                    took = end;
                    break;
                }
            }
            // Letters that only begin one, `zh` of `zhong`, stand alone
            // until the rest of them comes; where nothing starts with a
            // letter, it stands alone for good.
            if took == 0 {
                took = (1..=rest.len())
                    .rev()
                    .find(|&end| table.keys().any(|key| key.starts_with(&rest[..end])))
                    .unwrap_or(1);
            }
            parts.push(&rest[..took]);
            rest = &rest[took..];
        }
        parts.join(" ")
    }

    /// Which page of candidates is shown.
    pub fn page(&self) -> usize {
        self.page
    }

    /// Show the page after this one, wrapping round to the first.
    pub fn more(&mut self) {
        let (_, pages) = self.candidates();
        if pages > 1 {
            self.page = (self.page + 1) % pages;
        }
    }

    /// Show the page before this one, wrapping round to the last.
    pub fn less(&mut self) {
        let (_, pages) = self.candidates();
        if pages > 1 {
            self.page = (self.page + pages - 1) % pages;
        }
    }

    /// The letters themselves, taken whole: what the return key keeps in
    /// the field when no hanzi is chosen.
    pub fn letters(&mut self) -> String {
        self.page = 0;
        std::mem::take(&mut self.typed)
    }

    /// What a candidate puts in the field, and the letters it takes with it.
    pub fn choose(&mut self, index: usize) -> Option<String> {
        let (list, _) = self.candidates();
        let (picked, end) = list.get(index)?.clone();
        self.typed.drain(..end);
        self.page = 0;
        Some(picked)
    }

    /// The first candidate, which space takes.
    pub fn first(&mut self) -> Option<String> {
        self.choose(0)
    }
}

/// The words of more than one hanzi, read once from the table, in the
/// order of the file: the commonest first.
fn phrases() -> &'static Vec<(&'static str, &'static str)> {
    static READ: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    READ.get_or_init(|| {
        let mut out = Vec::new();
        for line in PHRASES.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.splitn(2, ' ');
            let (Some(pinyin), Some(word)) = (parts.next(), parts.next()) else { continue };
            out.push((pinyin, word));
        }
        out
    })
}

/// The dictionary the DP segmenter reads: every word of the phrase table,
/// its pinyin split into syllables by the syllable table.  Single hanzi
/// are left to `spelled()`, so this table stays words-only and small.
fn segment_dict() -> &'static crate::dict::Dict {
    static READ: OnceLock<crate::dict::Dict> = OnceLock::new();
    READ.get_or_init(|| {
        let table = table();
        let mut d = crate::dict::Dict::default();
        for &(pinyin, word) in phrases() {
            let mut syls: Vec<String> = Vec::new();
            let mut rest = pinyin;
            while !rest.is_empty() {
                let mut took = 0;
                for end in (1..=rest.len()).rev() {
                    if table.contains_key(&rest[..end]) {
                        took = end;
                        break;
                    }
                }
                if took == 0 {
                    took = (1..=rest.len())
                        .rev()
                        .find(|&end| table.keys().any(|k| k.starts_with(&rest[..end])))
                        .unwrap_or(1);
                }
                syls.push(rest[..took].to_string());
                rest = &rest[took..];
            }
            for s in &syls {
                d.syllables.insert(s.clone());
            }
            let key: String = syls.concat();
            d.by_pinyin.entry(key).or_default().push(crate::dict::DictEntry {
                word: word.to_string(),
                syllables: syls,
                freq: 1,
            });
        }
        d
    })
}

/// The first letter of each syllable, the syllables themselves, and the
/// word: `lj` of `laji` 垃圾.  The pinyin is split greedily by the
/// syllable table.  Read once from the table.
fn phrase_initials() -> &'static Vec<(String, Vec<&'static str>, &'static str)> {
    static READ: OnceLock<Vec<(String, Vec<&'static str>, &'static str)>> = OnceLock::new();
    READ.get_or_init(|| {
        let table = table();
        let mut out = Vec::new();
        for &(pinyin, word) in phrases() {
            let mut initials = String::new();
            let mut syls: Vec<&str> = Vec::new();
            let mut rest = pinyin;
            while !rest.is_empty() {
                // The longest syllable at the front of what is left.
                let mut took = 0;
                for end in (1..=rest.len()).rev() {
                    if table.contains_key(&rest[..end]) {
                        took = end;
                        break;
                    }
                }
                if took == 0 {
                    // A letter that only begins one, `zh` of `zhong`.
                    took = (1..=rest.len())
                        .rev()
                        .find(|&end| table.keys().any(|key| key.starts_with(&rest[..end])))
                        .unwrap_or(1);
                }
                syls.push(&rest[..took]);
                initials.push(rest.as_bytes()[0] as char);
                rest = &rest[took..];
            }
            out.push((initials, syls, word));
        }
        out
    })
}

/// Whether `typed` matches `syls` as full pinyin, first-letter
/// abbreviations, or a mix: `nhao` matches `nihao` (`n` + `hao`), and
/// `nh` matches it (`n` + `h`) too.
fn matches_mixed(typed: &str, syls: &[&str]) -> bool {
    fn go(t: &[u8], syls: &[&str], ti: usize, si: usize) -> bool {
        if si == syls.len() {
            return ti == t.len();
        }
        let syl = syls[si].as_bytes();
        // The whole syllable: `hao` of `nihao`.
        if t.len() - ti >= syl.len() && t[ti..ti + syl.len()] == *syl {
            if go(t, syls, ti + syl.len(), si + 1) {
                return true;
            }
        }
        // Just its first letter: `n` of `nihao`.
        if ti < t.len() && t[ti] == syl[0] {
            if go(t, syls, ti + 1, si + 1) {
                return true;
            }
        }
        false
    }
    go(typed.as_bytes(), syls, 0, 0)
}

/// The syllables and their hanzi, read once from the table, kept in the
/// order of the syllables themselves so a prefix's hanzi come the
/// commonest syllable first.
fn table() -> &'static BTreeMap<&'static str, &'static str> {
    static READ: OnceLock<BTreeMap<&'static str, &'static str>> = OnceLock::new();
    READ.get_or_init(|| {
        let mut map = BTreeMap::new();
        for line in TABLE.lines() {
            let mut parts = line.splitn(2, ' ');
            let (Some(syllable), Some(hanzi)) = (parts.next(), parts.next()) else { continue };
            map.insert(syllable, hanzi);
        }
        map
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ni_offers_the_hanzi_that_read_as_it() {
        let mut p = Pinyin::default();
        p.turn(true);
        p.letter('n');
        p.letter('i');
        // 你 sits partway down the `ni` list, so look across all pages.
        let (_, pages) = p.candidates();
        let mut all: Vec<String> = Vec::new();
        for _ in 0..pages {
            let (list, _) = p.candidates();
            all.extend(list.into_iter().map(|(c, _)| c));
            p.more();
        }
        assert!(all.iter().any(|c| c == "你"), "ni offers the hanzi 你 across pages: {:?}", all);
    }

    #[test]
    fn a_single_letter_offers_what_it_can_be() {
        let mut p = Pinyin::default();
        p.turn(true);
        p.letter('b');
        let (list, _) = p.candidates();
        assert!(!list.is_empty(), "a letter on its own shows what it can be");
    }

    #[test]
    fn what_is_typed_shows_its_syllables_apart() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "beifen".chars() {
            p.letter(ch);
        }
        assert_eq!(p.segments(), "bei fen");
    }

    #[test]
    fn a_chosen_word_takes_its_whole_pinyin_away() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "nihao".chars() {
            p.letter(ch);
        }
        assert_eq!(p.choose(0).as_deref(), Some("你好"), "the word comes first");
        assert_eq!(p.typed(), "");
    }

    #[test]
    fn a_chosen_hanzi_takes_its_syllable_away() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "nihao".chars() {
            p.letter(ch);
        }
        // Whatever the second candidate is, it is a one-syllable hanzi of
        // `ni`, so choosing it takes `ni` and leaves `hao`.
        let (list, _) = p.candidates();
        let second = list[1].0.clone();
        assert_eq!(p.choose(1).as_deref(), Some(second.as_str()));
        assert_eq!(p.typed(), "hao", "choosing the second candidate takes the first syllable");
    }

    #[test]
    fn backspace_takes_back_a_letter_and_then_says_it_has_none() {
        let mut p = Pinyin::default();
        p.turn(true);
        p.letter('a');
        assert!(p.erase());
        assert!(!p.erase());
    }

    #[test]
    fn turning_pinyin_off_forgets_what_was_typed() {
        let mut p = Pinyin::default();
        p.turn(true);
        p.letter('n');
        p.turn(false);
        assert!(!p.waiting());
    }

    #[test]
    fn pinyin_initials_offer_the_words_they_stand_for() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "lj".chars() {
            p.letter(ch);
        }
        let (list, _) = p.candidates();
        assert!(
            list.iter().any(|(c, _)| c == "垃圾"),
            "`lj` offers 垃圾 (la-ji): {:?}",
            list.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn pinyin_initials_take_the_letters_typed() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "lj".chars() {
            p.letter(ch);
        }
        let (list, _) = p.candidates();
        let (_, end) = list.iter().find(|(c, _)| c == "垃圾").expect("垃圾 is offered");
        assert_eq!(*end, 2, "the word takes both letters of `lj`");
    }

    #[test]
    fn mixed_full_and_abbreviated_pinyin_offers_words() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "nhao".chars() {
            p.letter(ch);
        }
        let (list, _) = p.candidates();
        assert!(
            list.iter().any(|(c, _)| c == "你好"),
            "`nhao` (n + hao) offers 你好: {:?}",
            list.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn mixed_pinyin_takes_the_letters_typed() {
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "nhao".chars() {
            p.letter(ch);
        }
        let (list, _) = p.candidates();
        let (_, end) = list.iter().find(|(c, _)| c == "你好").expect("你好 is offered");
        assert_eq!(*end, 4, "the word takes all four letters of `nhao`");
    }

    #[test]
    fn a_run_of_letters_offers_a_word_combo() {
        // fencishuru -> fenci (word) + shuru (word): the segmenter joins
        // them into one multi-word candidate the old phrase table cannot.
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "fencishuru".chars() {
            p.letter(ch);
        }
        let (list, _) = p.candidates();
        let combo = list.iter().find(|(c, _)| c == "分词输入");
        assert!(combo.is_some(), "expected 分词输入 in {:?}",
            list.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>());
        assert_eq!(combo.unwrap().1, 10);
    }

    #[test]
    fn unknown_letters_fall_back_to_something() {
        // Letters that spell no syllable must still offer candidates
        // (the spelled() fallback), never an empty bar.
        let mut p = Pinyin::default();
        p.turn(true);
        for ch in "xyz".chars() {
            p.letter(ch);
        }
        let (list, _) = p.candidates();
        assert!(!list.is_empty(), "an unknown run must fall back, not empty");
    }
}
