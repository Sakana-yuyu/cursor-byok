//! Picks the skills worth putting in a request's prompt: the always-on
//! `find-skills`, the skills the user names, and the best matches of the
//! request text against each skill's name and description (BM25).
//! Go `skill_activator.go`.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::skill_store::{GlobalSkill, filter_excluding_paths, go_lower};

/// Scored skills picked per request, not counting the always-on one.
pub const TOP_K: usize = 3;
/// Scores must be above this; 0 means any shared word counts.
pub const THRESHOLD: f64 = 0.0;
/// Most skills put into one prompt, the always-on one included.
pub const MAX_INJECT: usize = 4;
pub const META_SKILL: &str = "find-skills";
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

fn is_letter(c: char) -> bool {
    use GeneralCategory::*;
    matches!(
        get_general_category(c),
        UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter
    )
}

fn is_digit(c: char) -> bool {
    get_general_category(c) == GeneralCategory::DecimalNumber
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

fn is_stopword(word: &str) -> bool {
    const WORDS: &[&str] = &[
        "the", "a", "an", "is", "are", "of", "to", "in", "on", "for", "and", "or", "with", "when",
        "use", "using", "this", "that", "it", "as", "by", "be", "any", "before", "after", "not",
        "you", "they", "their", "的", "了", "在", "是", "和", "与", "用", "为", "对", "把", "被",
        "让", "使", "你", "我", "他", "她", "它", "们", "个", "这", "那", "帮", "需要", "时", "当",
        "新", "更",
    ];
    if WORDS.contains(&word) {
        return true;
    }
    let mut chars = word.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if c < '\u{4E00}')
}

fn has_word_char(word: &str) -> bool {
    word.chars().any(|c| is_letter(c) || is_digit(c))
}

/// Go's `strings.ToLower` followed by trimming.
fn lower(text: &str) -> String {
    go_lower(text.trim())
}

/// Splits text into lower-case words without stop words or punctuation,
/// each word once, in order of first appearance.
pub fn tokenize(text: &str) -> Vec<String> {
    let text = lower(text);
    if text.is_empty() {
        return Vec::new();
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut add = |raw: &str| {
        let word = raw.trim();
        if word.is_empty() || is_stopword(word) || !has_word_char(word) {
            return;
        }
        if seen.insert(word.to_owned()) {
            tokens.push(word.to_owned());
        }
    };
    if contains_cjk(&text) {
        for word in crate::skill_segment::cut(&text) {
            add(&word);
        }
    }
    let mut current = String::new();
    for c in text.chars() {
        if (is_letter(c) && c < '\u{4E00}') || is_digit(c) {
            current.push(c);
        } else if !current.is_empty() {
            add(&current);
            current.clear();
        }
    }
    if !current.is_empty() {
        add(&current);
    }
    tokens
}

struct Doc {
    term_freq: HashMap<String, usize>,
    len: usize,
}

struct Index {
    docs: Vec<Doc>,
    term_docs: HashMap<String, usize>,
    avg_len: f64,
    name_to_doc: HashMap<String, usize>,
    fingerprint: String,
}

fn fingerprint(skills: &[GlobalSkill]) -> String {
    let mut text = String::new();
    for skill in skills {
        text.push_str(&skill.name);
        text.push('|');
        text.push_str(&skill.content_hash);
        text.push('\n');
    }
    text
}

fn build_index(skills: &[GlobalSkill], fingerprint: String) -> Index {
    let mut docs = Vec::new();
    let mut term_docs: HashMap<String, usize> = HashMap::new();
    let mut name_to_doc = HashMap::new();
    let mut total = 0;
    for (i, skill) in skills.iter().enumerate() {
        let text = format!("{} {}", skill.name.trim(), skill.description.trim());
        let terms = tokenize(&text);
        let mut term_freq: HashMap<String, usize> = HashMap::new();
        for term in &terms {
            *term_freq.entry(term.clone()).or_default() += 1;
        }
        for term in term_freq.keys() {
            *term_docs.entry(term.clone()).or_default() += 1;
        }
        total += terms.len();
        // A later skill of the same name takes the name, as in Go.
        name_to_doc.insert(go_lower(&skill.name), i);
        docs.push(Doc {
            len: terms.len(),
            term_freq,
        });
    }
    let avg_len = if docs.is_empty() {
        0.0
    } else {
        total as f64 / docs.len() as f64
    };
    Index {
        docs,
        term_docs,
        avg_len,
        name_to_doc,
        fingerprint,
    }
}

fn bm25(index: &Index, doc_index: usize, query: &[String]) -> f64 {
    let Some(doc) = index.docs.get(doc_index) else {
        return 0.0;
    };
    if query.is_empty() || doc.len == 0 {
        return 0.0;
    }
    let n = index.docs.len() as f64;
    let mut score = 0.0;
    let mut seen: HashSet<&str> = HashSet::new();
    for term in query {
        if !seen.insert(term) {
            continue;
        }
        let tf = doc.term_freq.get(term).copied().unwrap_or(0);
        if tf == 0 {
            continue;
        }
        let df = index.term_docs.get(term).copied().unwrap_or(0);
        if df == 0 {
            continue;
        }
        let idf = ((n - df as f64 + 0.5) / (df as f64 + 0.5) + 1.0).ln();
        let denom = tf as f64 + BM25_K1 * (1.0 - BM25_B + BM25_B * doc.len as f64 / index.avg_len);
        if denom == 0.0 {
            continue;
        }
        score += idf * (tf as f64 * (BM25_K1 + 1.0)) / denom;
    }
    score
}

/// Where a whole skill name (also as `/name` or `$name`) is in the text, or
/// none. A name followed by more name characters does not count.
pub fn mention_offset(query_lower: &str, name_lower: &str) -> Option<usize> {
    if name_lower.is_empty() {
        return None;
    }
    let is_name_byte = |b: u8| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.');
    let bytes = query_lower.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        let relative = query_lower.get(start..)?.find(name_lower)?;
        let index = start + relative;
        let end = index + name_lower.len();
        if (index == 0 || !is_name_byte(bytes[index - 1]))
            && (end == bytes.len() || !is_name_byte(bytes[end]))
        {
            return Some(index);
        }
        start = end;
    }
    None
}

#[derive(Default)]
pub struct SkillActivator {
    index: Mutex<Option<Index>>,
}

struct Scored {
    skill: GlobalSkill,
    score: f64,
    from_parent: bool,
    explicit: Option<usize>,
}

impl SkillActivator {
    pub fn new() -> Self {
        Self::default()
    }

    /// The skills to inject: the always-on one, then those the user named in
    /// the order named, then the best matches. `parent_activated` are the
    /// names the parent conversation used; they stay candidates.
    pub fn activate(
        &self,
        skills: Vec<GlobalSkill>,
        query: &str,
        parent_activated: &[String],
        excluded_paths: &HashSet<String>,
    ) -> Vec<GlobalSkill> {
        let skills = filter_excluding_paths(skills, excluded_paths);
        if skills.is_empty() {
            return Vec::new();
        }
        let print = fingerprint(&skills);
        let mut cached = self.index.lock().unwrap_or_else(|e| e.into_inner());
        if cached
            .as_ref()
            .is_none_or(|index| index.fingerprint != print)
        {
            *cached = Some(build_index(&skills, print));
        }
        let index = cached.as_ref().expect("index was just built");

        let mut meta = Vec::new();
        let mut others = Vec::new();
        for skill in skills {
            if go_lower(&skill.name) == META_SKILL {
                meta.push(skill);
            } else {
                others.push(skill);
            }
        }
        let query_terms = tokenize(query);
        let parents: HashSet<String> = parent_activated
            .iter()
            .map(|name| go_lower(name.trim()))
            .filter(|name| !name.is_empty())
            .collect();
        let query_lower = go_lower(query);
        let mut explicit_count = 0;
        let mut results = Vec::new();
        for skill in others {
            let name_lower = go_lower(&skill.name);
            let Some(&doc_index) = index.name_to_doc.get(&name_lower) else {
                continue;
            };
            let mut score = bm25(index, doc_index, &query_terms);
            let from_parent = parents.contains(&name_lower);
            if from_parent && score <= THRESHOLD {
                score = 1e-9;
            }
            let explicit = mention_offset(&query_lower, &name_lower);
            if explicit.is_some() {
                explicit_count += 1;
            }
            if score > THRESHOLD || from_parent || explicit.is_some() {
                results.push(Scored {
                    skill,
                    score,
                    from_parent,
                    explicit,
                });
            }
        }
        results.sort_by(|a, b| {
            b.explicit
                .is_some()
                .cmp(&a.explicit.is_some())
                .then_with(|| match (a.explicit, b.explicit) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    _ => std::cmp::Ordering::Equal,
                })
                .then_with(|| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| b.from_parent.cmp(&a.from_parent))
                .then_with(|| a.skill.name.cmp(&b.skill.name))
        });
        let top_k = TOP_K.max(explicit_count).min(results.len());

        let mut seen: HashSet<String> = HashSet::new();
        let mut activated = Vec::new();
        let meta_count = meta.len();
        for skill in meta {
            if seen.insert(go_lower(&skill.name)) {
                activated.push(skill);
            }
        }
        for scored in results.into_iter().take(top_k) {
            if seen.insert(go_lower(&scored.skill.name)) {
                activated.push(scored.skill);
            }
        }
        let limit = MAX_INJECT.max(meta_count + explicit_count);
        activated.truncate(limit);
        activated
    }
}
