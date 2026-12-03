//! Deterministic, dependency-free semantic theme clustering.
//!
//! This is an experiment surface.  It reads the records supplied by the
//! caller, builds all representations in memory, and returns JSON values.  It
//! never writes a record, an index, a cache, or a generated label to disk.

use crate::mcp_json::{self, Value};
use crate::util::{notfound_hint, EE, R};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

const DEFAULT_RANK: usize = 64;
const DEFAULT_NEIGHBORS: usize = 12;
const DEFAULT_SIMILARITY: f64 = 0.50;
const DEFAULT_LEXICAL_WEIGHT: f64 = 0.35;
const DEFAULT_MIN_CLUSTER: usize = 3;
const DEFAULT_MAX_OVERLAP: usize = 3;
const DEFAULT_ITERS: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputMode {
    Title,
    Full,
}

impl InputMode {
    pub fn parse(v: &str) -> R<InputMode> {
        match v.to_ascii_lowercase().as_str() {
            "title" | "t" => Ok(InputMode::Title),
            "full" | "f" => Ok(InputMode::Full),
            _ => Err(EE::Usage(format!("theme 不支持输入模式 `{v}`；可用 title/full"))),
        }
    }
    pub fn name(self) -> &'static str {
        match self { InputMode::Title => "title", InputMode::Full => "full" }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Algorithm {
    APlus,
    APlusPlus,
}

impl Algorithm {
    pub fn parse(v: &str) -> R<Algorithm> {
        match v.to_ascii_lowercase().as_str() {
            "a+" | "aplus" | "a" => Ok(Algorithm::APlus),
            "a++" | "aplusplus" | "pp" => Ok(Algorithm::APlusPlus),
            _ => Err(EE::Usage(format!("theme 不支持算法 `{v}`；可用 aplus/aplusplus"))),
        }
    }
    pub fn name(self) -> &'static str {
        match self { Algorithm::APlus => "a+", Algorithm::APlusPlus => "a++" }
    }
}

#[derive(Clone, Debug)]
pub struct ThemeRecord {
    pub id: String,
    pub plane: String,
    pub title: String,
    pub content: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub algorithm: Algorithm,
    pub input: InputMode,
    pub rank: usize,
    pub neighbors: usize,
    pub similarity: f64,
    pub lexical_weight: f64,
    pub min_cluster: usize,
    pub max_overlap: usize,
    pub iterations: usize,
}

impl Config {
    pub fn new(algorithm: Algorithm, input: InputMode) -> Config {
        Config {
            algorithm,
            input,
            rank: DEFAULT_RANK,
            neighbors: DEFAULT_NEIGHBORS,
            similarity: DEFAULT_SIMILARITY,
            lexical_weight: DEFAULT_LEXICAL_WEIGHT,
            min_cluster: DEFAULT_MIN_CLUSTER,
            max_overlap: DEFAULT_MAX_OVERLAP,
            iterations: DEFAULT_ITERS,
        }
    }
}

pub enum Request<'a> {
    Themes,
    Search { query: &'a str, limit: usize },
    Members { id: &'a str },
    ClusterMembers { cluster: &'a str },
}

#[derive(Clone)]
struct Doc {
    id: String,
    plane: String,
    title: String,
    input: String,
}

#[derive(Clone)]
struct Matrix {
    docs: Vec<Vec<(usize, f32)>>,
    words: Vec<String>,
    df: Vec<usize>,
    norms: Vec<f32>,
}

#[derive(Clone)]
struct Cluster {
    /// Stable handle for this theme. Derived from the config plus the phrase and
    /// the sorted member ids, so the same theme keeps the same id across runs and
    /// `theme-members --cluster` can name a block a reader just saw.
    id: String,
    members: Vec<usize>,
    average: f32,
    phrase: String,
    coverage: f32,
}

struct Computed {
    docs: Vec<Doc>,
    matrix: Matrix,
    vectors: Vec<Vec<f32>>,
    basis: Basis,
    clusters: Vec<Cluster>,
    matrix_ms: u128,
    svd_ms: u128,
    cluster_ms: u128,
}

fn number(value: f64) -> Value { Value::n(format!("{value:.6}")) }
fn float(value: f32) -> Value { number(value as f64) }
fn ceil_half(n: usize) -> usize { (n + 1) / 2 }

fn xorshift(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    (*seed as f32) / (u32::MAX as f32)
}

fn normalize(values: &mut [f32]) {
    let mut sum = 0.0f32;
    for value in values.iter() { sum += *value * *value; }
    let norm = sum.sqrt();
    if norm > 1e-12 { for value in values.iter_mut() { *value /= norm; } }
}

fn tokens(text: &str, algorithm: Algorithm) -> Vec<String> {
    let mut out = crate::semantic::tokenize(text);
    if algorithm == Algorithm::APlusPlus {
        let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
        for width in 3..=4 {
            for window in chars.windows(width) {
                if window.iter().all(|c| *c >= '\u{3400}' && *c <= '\u{9fff}') {
                    out.push(window.iter().collect());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn make_docs(records: Vec<ThemeRecord>, config: &Config) -> Vec<Doc> {
    let mut docs: Vec<Doc> = records.into_iter().map(|record| {
        let content = record.content.unwrap_or_default();
        let input = match config.input {
            InputMode::Title => record.title.clone(),
            InputMode::Full => format!("{} {}", record.title, content),
        };
        Doc {
            id: record.id,
            plane: record.plane,
            title: record.title,
            input,
        }
    }).collect();
    docs.sort_by(|a, b| a.id.cmp(&b.id));
    docs
}

fn build_matrix(docs: &[Doc], algorithm: Algorithm) -> Matrix {
    let token_docs: Vec<Vec<String>> = docs.iter().map(|doc| tokens(&doc.input, algorithm)).collect();
    let mut df_map: BTreeMap<String, usize> = BTreeMap::new();
    for terms in &token_docs {
        let mut seen = BTreeSet::new();
        for term in terms { seen.insert(term.clone()); }
        for term in seen { *df_map.entry(term).or_insert(0) += 1; }
    }
    let n = docs.len().max(1);
    // A word in more than a tenth of the records cannot separate them. Title input
    // survived the old half-of-the-corpus cut because titles are short and specific;
    // full input did not. Bodies share long boilerplate, so thousands of mid-frequency
    // words survived, every document vector leaned the same way, and the mean pairwise
    // cosine was 0.238 (full) against 0.027 (title).
    let ceiling = (n / 10).max(2);
    let mut words: Vec<String> = df_map.iter()
        .filter(|(_, df)| **df >= 2 && **df <= ceiling)
        .map(|(word, _)| word.clone())
        .collect();
    if words.is_empty() { words = df_map.keys().cloned().collect(); }
    let ids: BTreeMap<String, usize> = words.iter().cloned().enumerate().map(|(i, w)| (w, i)).collect();
    let df: Vec<usize> = words.iter().map(|word| *df_map.get(word).unwrap_or(&1)).collect();
    let mut sparse = Vec::with_capacity(token_docs.len());
    let mut norms = Vec::with_capacity(token_docs.len());
    for terms in token_docs {
        let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
        for term in terms {
            if let Some(&id) = ids.get(&term) { *counts.entry(id).or_insert(0) += 1; }
        }
        let mut row = Vec::with_capacity(counts.len());
        let mut norm = 0.0f32;
        for (id, count) in counts {
            let idf = ((n as f32 + 1.0) / (df[id] as f32 + 1.0)).ln() + 1.0;
            let weight = (1.0 + (count as f32).ln()) * idf;
            norm += weight * weight;
            row.push((id, weight));
        }
        // Row-normalise before decomposition. Without this the leading singular
        // vector tracks document length rather than content: full-text records carry
        // far more terms than titles, every document projects positively onto that
        // direction, and the mean pairwise cosine inflates from 0.023 to 0.229.
        let length = norm.sqrt();
        if length > 1e-9 { for entry in row.iter_mut() { entry.1 /= length; } }
        norms.push(1.0);
        sparse.push(row);
    }
    Matrix { docs: sparse, words, df, norms }
}

fn sparse_cosine(a: &[(usize, f32)], an: f32, b: &[(usize, f32)], bn: f32) -> f32 {
    if an <= 1e-9 || bn <= 1e-9 { return 0.0; }
    let mut left = 0;
    let mut right = 0;
    let mut dot = 0.0;
    while left < a.len() && right < b.len() {
        if a[left].0 == b[right].0 {
            dot += a[left].1 * b[right].1;
            left += 1;
            right += 1;
        } else if a[left].0 < b[right].0 { left += 1; } else { right += 1; }
    }
    dot / (an * bn)
}

/// Reduced-space basis. Document vectors alone are not enough: a query has to be
/// folded into the *same* space, otherwise every query builds its own basis and
/// the scores collapse onto one value.
struct Basis {
    vectors: Vec<Vec<f32>>,
    left: Vec<Vec<f32>>,
    mean: Vec<f32>,
    actual: usize,
}

fn svd_documents(matrix: &Matrix, requested_rank: usize, iterations: usize) -> (Basis, u128) {
    let started = Instant::now();
    let documents = matrix.docs.len();
    let features = matrix.words.len();
    if documents == 0 || features == 0 {
        return (Basis { vectors: vec![Vec::new(); documents], left: Vec::new(), mean: Vec::new(), actual: 0 }, started.elapsed().as_millis());
    }
    let rank = requested_rank.min(documents.saturating_sub(1).max(1)).min(features);
    let mut left_basis: Vec<Vec<f32>> = Vec::new();
    let mut right_basis: Vec<Vec<f32>> = Vec::new();
    let mut singular: Vec<f32> = Vec::new();
    let mut seed = 0x9e37_79b9u32;
    for _ in 0..rank {
        let mut right = vec![0.0f32; documents];
        for value in right.iter_mut() { *value = xorshift(&mut seed) * 2.0 - 1.0; }
        normalize(&mut right);
        for _ in 0..iterations.max(1) {
            let mut left = vec![0.0f32; features];
            for doc in 0..documents { for &(feature, value) in &matrix.docs[doc] { left[feature] += value * right[doc]; } }
            for old in &left_basis {
                let mut projection = 0.0;
                for feature in 0..features { projection += left[feature] * old[feature]; }
                for feature in 0..features { left[feature] -= projection * old[feature]; }
            }
            let mut next = vec![0.0f32; documents];
            for doc in 0..documents { for &(feature, value) in &matrix.docs[doc] { next[doc] += value * left[feature]; } }
            for old in &right_basis {
                let mut projection = 0.0;
                for doc in 0..documents { projection += next[doc] * old[doc]; }
                for doc in 0..documents { next[doc] -= projection * old[doc]; }
            }
            normalize(&mut next);
            right = next;
        }
        let mut left = vec![0.0f32; features];
        for doc in 0..documents { for &(feature, value) in &matrix.docs[doc] { left[feature] += value * right[doc]; } }
        let mut sigma = 0.0;
        for value in &left { sigma += *value * *value; }
        let sigma = sigma.sqrt();
        if sigma <= 1e-7 { break; }
        for value in left.iter_mut() { *value /= sigma; }
        left_basis.push(left);
        right_basis.push(right);
        singular.push(sigma);
    }
    let actual = singular.len();
    let mut documents_out = vec![vec![0.0f32; actual]; documents];
    for doc in 0..documents { for component in 0..actual { documents_out[doc][component] = right_basis[component][doc] * singular[component]; } }
    // The rank truncation itself leaves a common component: dropping the tail of a
    // dense spectrum projects every document onto the same low-rank direction, which
    // is why full input reached mean pairwise cosine 0.229 from a raw 0.023. Removing
    // the corpus mean afterwards cancels it; without this step the vectors are not
    // comparable.
    let mut mean = vec![0.0f32; actual];
    for vector in &documents_out { for component in 0..actual { mean[component] += vector[component]; } }
    if documents > 0 { for value in mean.iter_mut() { *value /= documents as f32; } }
    for vector in documents_out.iter_mut() { for component in 0..actual { vector[component] -= mean[component]; } normalize(vector); }
    (Basis { vectors: documents_out, left: left_basis, mean, actual }, started.elapsed().as_millis())
}

fn dense_cosine(a: &[f32], b: &[f32]) -> f32 {
    let width = a.len().min(b.len());
    let mut dot = 0.0;
    let mut an = 0.0;
    let mut bn = 0.0;
    for i in 0..width { dot += a[i] * b[i]; an += a[i] * a[i]; bn += b[i] * b[i]; }
    if an <= 1e-9 || bn <= 1e-9 { 0.0 } else { dot / (an.sqrt() * bn.sqrt()) }
}

/// Fold a query into the corpus basis. Re-running the decomposition with the query
/// appended gave every query its own basis, so the query ended up near-orthogonal
/// to every record and all scores collapsed onto one value.
fn project_query(basis: &Basis, matrix: &Matrix, terms: &[String]) -> Vec<f32> {
    if basis.actual == 0 { return Vec::new(); }
    let ids: BTreeMap<&str, usize> = matrix.words.iter().enumerate().map(|(i, w)| (w.as_str(), i)).collect();
    let n = matrix.docs.len().max(1) as f32;
    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    for term in terms {
        if let Some(&id) = ids.get(term.as_str()) { *counts.entry(id).or_insert(0) += 1; }
    }
    let mut row: Vec<(usize, f32)> = Vec::with_capacity(counts.len());
    for (id, count) in counts {
        let idf = ((n + 1.0) / (matrix.df[id] as f32 + 1.0)).ln() + 1.0;
        row.push((id, (1.0 + (count as f32).ln()) * idf));
    }
    row.sort_by_key(|entry| entry.0);
    let mut vector = vec![0.0f32; basis.actual];
    for component in 0..basis.actual {
        let left = &basis.left[component];
        let mut dot = 0.0f32;
        for &(feature, weight) in &row { dot += weight * left[feature]; }
        vector[component] = dot;
    }
    for component in 0..basis.actual { vector[component] -= basis.mean[component]; }
    normalize(&mut vector);
    vector
}

fn pair_score(i: usize, j: usize, vectors: &[Vec<f32>], matrix: &Matrix, config: &Config) -> f32 {
    let semantic = dense_cosine(&vectors[i], &vectors[j]);
    if config.algorithm == Algorithm::APlus { return semantic; }
    let lexical = sparse_cosine(&matrix.docs[i], matrix.norms[i], &matrix.docs[j], matrix.norms[j]);
    let weight = config.lexical_weight.clamp(0.0, 1.0) as f32;
    semantic * (1.0 - weight) + lexical * weight
}

/// Characters that act as a hard separator inside a title.
///
/// Only particles and prepositions that essentially never sit inside a common
/// two-character word belong here. The list was once much wider (`并`、`则`、`为`、
/// `会`、`对` …), and splitting on those broke real words in half: `合并` became
/// `记忆插件合`, `规则` became `规`. Cutting on a character that also forms words
/// manufactures the very fragments this is meant to prevent.
const GLUE_CHARS: &[char] = &[
    '的', '了', '与', '和', '在', '把', '被', '是', '而', '也', '又', '只',
    '吗', '呢', '吧', '啊', '着', '给', '将', '从', '向', '往',
    '不', '没', '别', '很', '太', '更', '最', '再', '才', '就', '都',
    '这', '那', '哪', '每', '各', '其', '该', '此', '之', '为',
    '及', '或', '若', '即', '且', '但', '却',
];

fn is_glue(c: char) -> bool { GLUE_CHARS.contains(&c) }

/// Candidate label terms for one title: whole CJK segments plus Latin words.
///
/// Every candidate is a span of the title that is bounded on both sides by a
/// separator (punctuation, a space, a glue character, or the end of the title),
/// so a reader can always find it as a word in the titles it summarises. The
/// earlier version generated every 2–6 character window inside a run, which is
/// how `数据前` (cut out of `数据前先…`) and `等于·前先` reached a label: those
/// spans are interior slices of a longer phrase, not words.
fn label_candidates(title: &str) -> BTreeSet<String> {
    let chars: Vec<char> = title.chars().collect();
    let cjk = |c: char| c >= '\u{3400}' && c <= '\u{9fff}';
    let mut out = BTreeSet::new();
    for word in title.split(|c: char| !c.is_alphanumeric()) {
        let word = word.trim().to_lowercase();
        if word.chars().count() >= 2 && !word.chars().any(cjk) { out.insert(word); }
    }
    let mut i = 0;
    while i < chars.len() {
        if !cjk(chars[i]) || is_glue(chars[i]) { i += 1; continue; }
        let start = i;
        while i < chars.len() && cjk(chars[i]) && !is_glue(chars[i]) { i += 1; }
        let segment = &chars[start..i];
        for width in 2..=6.min(segment.len()) {
            for window in segment.windows(width) {
                out.insert(window.iter().collect());
            }
        }
    }
    out
}


/// A label made only of digits, punctuation, or a stray figure is not a word:
/// `2026`、`v1`、`1234` describe a timestamp or a version counter, not a theme.
/// Keep at least two letters (CJK counts as letters) so `v287提示词精简` stays
/// legal while bare `2026` does not.
fn has_word_body(term: &str) -> bool {
    term.chars().filter(|c| c.is_alphabetic()).count() >= 2
}

fn count_docs_containing(docs: &[Doc], term: &str) -> usize {
    docs.iter().filter(|doc| doc.title.contains(term)).count()
}

/// True when `term` behaves like a word rather than a slice of one.
///
/// Windowing a Chinese title yields every interior substring, so `数据前` comes
/// out of `数据前先确认…` and `等于` out of `不等于`. A real word keeps its count
/// when you glue the next character on; a slice loses most of it. The test is
/// purely corpus statistics over the titles being grouped, so it needs no
/// dictionary: if some following character, appearing right after `term` in a
/// title, is present for at least half as many titles as `term` itself, this is
/// the head of a longer word and must not become a label.
fn is_whole_word(docs: &[Doc], term: &str) -> bool {
    let count = count_docs_containing(docs, term);
    if count == 0 { return false; }
    let mut continuations: BTreeMap<char, usize> = BTreeMap::new();
    let mut preceded: BTreeMap<char, usize> = BTreeMap::new();
    for doc in docs {
        let title = &doc.title;
        let mut from = 0;
        while let Some(found) = title[from..].find(term) {
            let at = from + found;
            let before = title[..at].chars().next_back();
            let after = title[at + term.len()..].chars().next();
            if let Some(next) = after { *continuations.entry(next).or_insert(0) += 1; }
            if let Some(prev) = before { *preceded.entry(prev).or_insert(0) += 1; }
            from = at + term.len();
            if from >= title.len() { break; }
        }
    }
    let glued = |counts: BTreeMap<char, usize>| counts.into_iter().any(|(c, n)| {
        // A separator on either side is what makes the span a word. Glue
        // characters are separators too: `环境变量与构建` ends `环境变量` at `与`, and
        // treating that as a continuation would reject the word itself.
        (c >= '\u{3400}' && c <= '\u{9fff}') && !is_glue(c) && n * 2 >= count
    });
    !glued(continuations) && !glued(preceded)
}

fn phrase_for(members: &[usize], docs: &[Doc]) -> (String, f32) {
    if members.is_empty() { return (String::new(), 0.0); }
    let required = ceil_half(members.len()).max(2);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for &member in members {
        for term in label_candidates(&docs[member].title) {
            *counts.entry(term).or_insert(0) += 1;
        }
    }
    let total = docs.len().max(1) as f32;
    // Sliding windows produce every prefix/suffix of the same phrase. When a
    // shorter window covers exactly the same documents as a longer one it is a
    // slice of that word, not a word of its own: `境变` / `变量` / `环境` all carry
    // the same count as `环境变量`, so only the longest of them may compete.
    let mut widened: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(_term, count)| *count >= required)
        .collect();
    widened.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.chars().count().cmp(&a.0.chars().count())).then_with(|| a.0.cmp(&b.0)));
    // A term is a word only if no other candidate covering at least as many
    // titles extends it. `移远学院` and `移远学` are both prefixes of
    // `移远学院学分`; keeping only the longest stops a fragment from standing in
    // for the word the titles actually contain. This is judged against every
    // candidate, not just the survivors of the pass below — otherwise a word
    // dropped as a slice of a longer one leaves its own prefix uncovered.
    // The longer word has to account for at least half of the shorter one's
    // titles; otherwise the two describe different sets of records and the
    // shorter is a word in its own right.
    let maximal: BTreeSet<String> = widened
        .iter()
        .filter(|(term, count)| {
            !widened.iter().any(|(longer, longer_count)| {
                longer != term && longer.contains(term.as_str()) && longer_count * 2 >= *count
            })
        })
        .map(|(term, _)| term.clone())
        .collect();
    widened.retain(|(term, _)| maximal.contains(term));
    let mut kept: Vec<(String, usize)> = Vec::new();
    for (term, count) in widened {
        let subsumed = kept.iter().any(|(longer, longer_count)| {
            *longer_count == count && longer.contains(&term)
        });
        if !subsumed { kept.push((term, count)); }
    }
    let mut candidates: Vec<(String, f32)> = kept
        .into_iter()
        .filter(|(term, count)| {
            // A term shared by a majority of the library is boilerplate rather
            // than the identity of this cluster.
            (*count * 4) <= docs.len().max(4) * 3 && has_word_body(term) && is_whole_word(docs, term)
        })
        .map(|(term, count)| {
            let df = count_docs_containing(docs, &term).max(count) as f32;
            let score = count as f32 * ((total + 1.0) / (df + 1.0)).ln();
            (term, score)
        })
        .collect();
    candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
    let mut selected = Vec::new();
    for (term, _) in candidates {
        // Two selected terms must not describe the same span of characters.
        // Sharing any two-character run (`提示` / `示词` / `提示词`) means one is a
        // slice of the other's context rather than a second, distinct keyword.
        let redundant = selected.iter().any(|old: &String| {
            if old.contains(&term) || term.contains(old) {
                return true;
            }
            let old_chars: Vec<char> = old.chars().collect();
            let term_chars: Vec<char> = term.chars().collect();
            if old_chars.len() < 2 || term_chars.len() < 2 {
                return old == &term;
            }
            old_chars.windows(2).any(|pair| term_chars.windows(2).any(|other| pair == other))
        });
        if redundant {
            continue;
        }
        selected.push(term);
        if selected.len() == 3 {
            break;
        }
    }
    // A single-word label is only trusted when that word covers the whole
    // cluster and is long enough to be a real term; otherwise the block is a set
    // of records that merely share a generic word and gets no label.
    let single_ok = selected.len() == 1
        && selected[0].chars().count() >= 3
        && members.iter().all(|&member| docs[member].title.contains(&selected[0]));
    if selected.len() < 2 && !single_ok { return (format!("未命名主题-{}", members.len()), 0.0); }
    let phrase = selected.join("·");
    let mut hit = 0;
    for &member in members {
        let title = docs[member].title.to_lowercase();
        if selected.iter().any(|term| title.contains(&term.to_lowercase())) {
            hit += 1;
        }
    }
    (phrase, hit as f32 / members.len().max(1) as f32)
}

/// Stable id for one emitted theme.
///
/// It is a function of the algorithm, the input mode, the label and the sorted
/// member ids — nothing volatile (no timing, no map iteration order), so a reader
/// can copy the id from `memory themes` and pass it to `theme-members --cluster`.
/// Record ids are sorted so member order cannot change the hash.
fn cluster_id<'a>(config: &Config, phrase: &str, mut member_ids: impl Iterator<Item = &'a str>) -> String {
    let mut ids: Vec<&str> = member_ids.by_ref().collect();
    ids.sort();
    let mut seed = String::with_capacity(64 + phrase.len() + ids.iter().map(|id| id.len() + 1).sum::<usize>());
    seed.push_str(config.algorithm.name());
    seed.push('\u{1f}');
    seed.push_str(config.input.name());
    seed.push('\u{1f}');
    seed.push_str(phrase);
    for id in ids {
        seed.push('\u{1f}');
        seed.push_str(id);
    }
    format!("theme-{}", crate::sha256::digest_prefix(seed.as_bytes(), 12))
}

fn make_clusters(docs: &[Doc], matrix: &Matrix, vectors: &[Vec<f32>], config: &Config) -> Vec<Cluster> {
    let n = docs.len();
    let mut scores = vec![vec![0.0f32; n]; n];
    for i in 0..n { for j in (i + 1)..n { let score = pair_score(i, j, vectors, matrix, config); scores[i][j] = score; scores[j][i] = score; } }
    let k = config.neighbors.max(1).min(n.saturating_sub(1));
    let mut neighbor_lists = vec![Vec::new(); n];
    for i in 0..n {
        let mut order: Vec<usize> = (0..n).filter(|&j| j != i).collect();
        order.sort_by(|&a, &b| scores[i][b].partial_cmp(&scores[i][a]).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.cmp(&b)));
        neighbor_lists[i] = order.into_iter().take(k).collect();
    }
    let mut candidates: Vec<(Vec<usize>, f32)> = Vec::new();
    for i in 0..n {
        let mut members = vec![i];
        for &j in &neighbor_lists[i] {
            if scores[i][j] < config.similarity as f32 { continue; }
            if config.algorithm == Algorithm::APlusPlus && !neighbor_lists[j].contains(&i) { continue; }
            members.push(j);
        }
        members.sort();
        members.dedup();
        if members.len() < config.min_cluster { continue; }
        let mut average = 0.0;
        let mut pairs = 0;
        for a in 0..members.len() { for b in (a + 1)..members.len() { average += scores[members[a]][members[b]]; pairs += 1; } }
        if pairs > 0 { average /= pairs as f32; }
        if average >= config.similarity as f32 * 0.85 { candidates.push((members, average)); }
    }
    candidates.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| b.0.len().cmp(&a.0.len())).then_with(|| a.0.cmp(&b.0)));
    // One theme per record group. Seeding from every document produced a
    // near-synonym candidate for each member, so the same records came out again
    // and again under slightly different labels. Here a candidate is discarded
    // when it would re-describe records already spent on an earlier cluster;
    // records are still allowed to sit in two clusters, but only up to the
    // overlap budget, and a cluster built mostly from spent records adds no new
    // theme.
    let mut assignments = vec![0usize; n];
    let overlap_budget = config.max_overlap.max(1);
    // Budget is spent only by clusters that are actually emitted. The earlier
    // version incremented for every accepted candidate and checked the cap with
    // a loop that only `break`s out of itself, so a rejected candidate could
    // burn a record's overlap budget without producing any block, and a cluster
    // over budget was emitted anyway. Both made `--max-overlap` advisory.
    let mut used_phrases: BTreeSet<String> = BTreeSet::new();
    let mut output: Vec<Cluster> = Vec::new();
    for (members, average) in candidates {
        if members.len() < config.min_cluster { continue; }
        if members.iter().any(|&member| assignments[member] >= overlap_budget) { continue; }
        let fresh = members.iter().filter(|member| assignments[**member] == 0).count();
        if fresh * 2 < members.len() { continue; }
        let duplicate = output.iter().any(|old| {
            let intersection = members.iter().filter(|member| old.members.binary_search(member).is_ok()).count();
            let union = members.len() + old.members.len() - intersection;
            let jaccard = union > 0 && intersection as f32 / union as f32 >= 0.82;
            let containment = !members.is_empty()
                && !old.members.is_empty()
                && intersection as f32 / members.len().min(old.members.len()) as f32 >= 0.80;
            jaccard || containment
        });
        if duplicate { continue; }
        let (phrase, coverage) = phrase_for(&members, docs);
        // A cluster without a title-grounded phrase is not a usable sentence
        // cloud. Leave its records available for a later candidate or the
        // explicit unclustered list instead of emitting a zero-coverage label.
        // Its budget is not spent either, because nothing was emitted.
        if coverage <= 0.0 { continue; }
        // Sentence clouds are read as a list, so two blocks carrying the same
        // label read as a bug even when their member sets differ slightly. The
        // first (highest-scoring) block keeps the label; later duplicates are
        // dropped and their records stay available in `unclustered`.
        if !used_phrases.insert(phrase.clone()) { continue; }
        for &member in &members { assignments[member] += 1; }
        let id = cluster_id(config, &phrase, members.iter().map(|&member| docs[member].id.as_str()));
        output.push(Cluster {
            id,
            members,
            average,
            phrase,
            coverage,
        });
    }
    output
}

fn compute(records: Vec<ThemeRecord>, config: &Config) -> Computed {
    let docs = make_docs(records, config);
    let matrix_started = Instant::now();
    let matrix = build_matrix(&docs, config.algorithm);
    let matrix_ms = matrix_started.elapsed().as_millis();
    let (basis, svd_ms) = svd_documents(&matrix, config.rank, config.iterations);
    let vectors = basis.vectors.clone();
    let cluster_started = Instant::now();
    let clusters = make_clusters(&docs, &matrix, &vectors, config);
    let cluster_ms = cluster_started.elapsed().as_millis();
    Computed { docs, matrix, vectors, basis, clusters, matrix_ms, svd_ms, cluster_ms }
}

fn cluster_value(cluster: &Cluster, docs: &[Doc], score: impl Fn(usize) -> f32) -> Value {
    let members = cluster.members.iter().map(|&index| Value::obj(BTreeMap::from([
        ("id".into(), Value::s(docs[index].id.clone())),
        ("plane".into(), Value::s(docs[index].plane.clone())),
        ("title".into(), Value::s(docs[index].title.clone())),
        ("score".into(), float(score(index))),
    ]))).collect();
    Value::obj(BTreeMap::from([
        ("id".into(), Value::s(cluster.id.clone())),
        ("phrase".into(), Value::s(cluster.phrase.clone())),
        ("members".into(), Value::arr(members)),
        ("size".into(), Value::n(cluster.members.len().to_string())),
        ("avg_similarity".into(), float(cluster.average)),
        ("anchor_coverage".into(), float(cluster.coverage)),
    ]))
}

fn themes_value(computed: &Computed, config: &Config, total_ms: u128) -> Value {
    let mut assigned = BTreeSet::new();
    let clusters: Vec<Value> = computed.clusters.iter().map(|cluster| {
        for member in &cluster.members { assigned.insert(*member); }
        cluster_value(cluster, &computed.docs, |_| cluster.average)
    }).collect();
    let unclustered = computed.docs.iter().enumerate().filter(|(i, _)| !assigned.contains(i)).map(|(_, doc)| Value::s(doc.id.clone())).collect();
    let mut planes = BTreeMap::new();
    for doc in &computed.docs { *planes.entry(doc.plane.clone()).or_insert(0usize) += 1; }
    let input_bytes: usize = computed.docs.iter().map(|doc| doc.input.len()).sum();
    let nnz: usize = computed.matrix.docs.iter().map(|row| row.len()).sum();
    let assignments: usize = computed.clusters.iter().map(|cluster| cluster.members.len()).sum();
    Value::obj(BTreeMap::from([
        ("schema_version".into(), Value::s("theme-v1")),
        ("algorithm".into(), Value::s(config.algorithm.name())),
        ("input".into(), Value::s(config.input.name())),
        ("records".into(), Value::n(computed.docs.len().to_string())),
        ("planes".into(), Value::obj(planes.into_iter().map(|(k, v)| (k, Value::n(v.to_string()))).collect())),
        ("rank".into(), Value::n(computed.vectors.first().map(|v| v.len()).unwrap_or(0).to_string())),
        ("clusters".into(), Value::arr(clusters)),
        ("unclustered".into(), Value::arr(unclustered)),
        ("stats".into(), Value::obj(BTreeMap::from([
            ("input_bytes".into(), Value::n(input_bytes.to_string())),
            ("title_bytes".into(), Value::n(computed.docs.iter().map(|d| d.title.len()).sum::<usize>().to_string())),
            ("content_bytes".into(), Value::n(computed.docs.iter().map(|d| d.input.len().saturating_sub(d.title.len())).sum::<usize>().to_string())),
            ("vocab_total".into(), Value::n(computed.matrix.words.len().to_string())),
            ("sparse_nnz".into(), Value::n(nnz.to_string())),
            ("assigned_unique".into(), Value::n(assigned.len().to_string())),
            ("overlap_assignments".into(), Value::n(assignments.saturating_sub(assigned.len()).to_string())),
            ("elapsed_ms".into(), Value::obj(BTreeMap::from([
                ("matrix".into(), Value::n(computed.matrix_ms.to_string())),
                ("svd".into(), Value::n(computed.svd_ms.to_string())),
                ("cluster".into(), Value::n(computed.cluster_ms.to_string())),
                ("total".into(), Value::n(total_ms.to_string())),
            ]))),
        ]))),
    ]))
}

fn search_value(computed: &Computed, config: &Config, query_text: &str, query: Vec<f32>, lexical_row: &[(usize, f32)], lexical_norm: f32, limit: usize, total_ms: u128) -> Value {
    let mut ranked: Vec<(usize, f32)> = (0..computed.docs.len()).map(|i| {
        let semantic = dense_cosine(&query, &computed.vectors[i]);
        let lexical = sparse_cosine(lexical_row, lexical_norm, &computed.matrix.docs[i], computed.matrix.norms[i]);
        let score = if config.algorithm == Algorithm::APlus { semantic } else {
            let weight = config.lexical_weight.clamp(0.0, 1.0) as f32;
            semantic * (1.0 - weight) + lexical * weight
        };
        (i, score)
    }).collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| computed.docs[a.0].id.cmp(&computed.docs[b.0].id)));
    ranked.truncate(limit.max(1).min(100));
    let items = ranked.into_iter().map(|(i, score)| Value::obj(BTreeMap::from([
        ("id".into(), Value::s(computed.docs[i].id.clone())),
        ("plane".into(), Value::s(computed.docs[i].plane.clone())),
        ("title".into(), Value::s(computed.docs[i].title.clone())),
        ("score".into(), float(score)),
    ]))).collect();
    Value::obj(BTreeMap::from([
        ("schema_version".into(), Value::s("theme-search-v1")),
        ("algorithm".into(), Value::s(config.algorithm.name())),
        ("input".into(), Value::s(config.input.name())),
        ("query".into(), Value::s(query_text.to_string())),
        ("items".into(), Value::arr(items)),
        ("elapsed_ms".into(), Value::n(total_ms.to_string())),
    ]))
}

pub fn run(records: Vec<ThemeRecord>, config: Config, request: Request<'_>, _profile: bool) -> R<Value> {
    let started = Instant::now();
    match request {
        Request::Themes => Ok(themes_value(&compute(records, &config), &config, started.elapsed().as_millis())),
        Request::Members { id } => {
            // Only members of blocks that `memory themes` actually emitted are
            // reported: the caller is asking "which themes did I see for this
            // record", not "which candidate groupings could contain it".
            let computed = compute(records, &config);
            let mut clusters = Vec::new();
            for cluster in &computed.clusters {
                if cluster.members.iter().any(|&index| computed.docs[index].id == id) {
                    clusters.push(cluster_value(cluster, &computed.docs, |_| cluster.average));
                }
            }
            Ok(Value::obj(BTreeMap::from([
                ("schema_version".into(), Value::s("theme-members-v1")),
                ("algorithm".into(), Value::s(config.algorithm.name())),
                ("input".into(), Value::s(config.input.name())),
                ("selector".into(), Value::s("id")),
                ("id".into(), Value::s(id.to_string())),
                ("clusters".into(), Value::arr(clusters)),
            ])))
        }
        Request::ClusterMembers { cluster: wanted } => {
            let computed = compute(records, &config);
            let found = computed.clusters.iter().find(|cluster| cluster.id == wanted);

            // A cluster id is derived from the records and the config, so an id
            // that no longer matches means the library changed since the listing.
            // Say so instead of returning an empty list that looks like "no
            // members".
            let found = match found {
                Some(cluster) => cluster,
                None => {
                    return notfound_hint(
                        format!("没有匹配的主题簇 `{wanted}`"),
                        format!(
                            "簇 id 随记录增删变化；先跑 memory themes --algorithm {} --input {} --json 取当前 id",
                            config.algorithm.name(),
                            config.input.name()
                        ),
                    );
                }
            };
            let clusters = vec![cluster_value(found, &computed.docs, |_| found.average)];
            Ok(Value::obj(BTreeMap::from([
                ("schema_version".into(), Value::s("theme-members-v1")),
                ("algorithm".into(), Value::s(config.algorithm.name())),
                ("input".into(), Value::s(config.input.name())),
                ("selector".into(), Value::s("cluster")),
                ("cluster".into(), Value::s(wanted.to_string())),
                ("clusters".into(), Value::arr(clusters)),
            ])))
        }
        Request::Search { query, limit } => {
            // The query is projected onto the basis fitted from the records; it is
            // never appended as a record, because that would refit the basis and
            // give the query a direction of its own.
            let computed = compute(records, &config);
            let terms = tokens(query, config.algorithm);
            let vector = project_query(&computed.basis, &computed.matrix, &terms);
            let ids: BTreeMap<&str, usize> = computed.matrix.words.iter().enumerate().map(|(i, w)| (w.as_str(), i)).collect();
            let n = computed.matrix.docs.len().max(1) as f32;
            let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
            for term in &terms { if let Some(&id) = ids.get(term.as_str()) { *counts.entry(id).or_insert(0) += 1; } }
            let mut lexical_row: Vec<(usize, f32)> = Vec::new();
            let mut lexical_norm = 0.0f32;
            for (id, count) in counts {
                let idf = ((n + 1.0) / (computed.matrix.df[id] as f32 + 1.0)).ln() + 1.0;
                let weight = (1.0 + (count as f32).ln()) * idf;
                lexical_norm += weight * weight;
                lexical_row.push((id, weight));
            }
            lexical_row.sort_by_key(|entry| entry.0);
            Ok(search_value(&computed, &config, query, vector, &lexical_row, lexical_norm.sqrt(), limit, started.elapsed().as_millis()))
        }
    }
}

pub fn stringify(value: &Value) -> String { mcp_json::stringify(value) }

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<ThemeRecord> {
        vec![
            ThemeRecord { id: "a1".into(), plane: "long_term".into(), title: "alpha bridge one".into(), content: Some("alpha bridge details".into()) },
            ThemeRecord { id: "a2".into(), plane: "long_term".into(), title: "alpha bridge two".into(), content: Some("alpha bridge details".into()) },
            ThemeRecord { id: "b1".into(), plane: "episodic".into(), title: "beta cache one".into(), content: Some("beta cache details".into()) },
            ThemeRecord { id: "b2".into(), plane: "episodic".into(), title: "beta cache two".into(), content: Some("beta cache details".into()) },
        ]
    }

    #[test]
    fn output_is_deterministic() {
        let records = fixture();
        let config = Config { rank: 8, neighbors: 3, similarity: 0.2, ..Config::new(Algorithm::APlus, InputMode::Title) };
        let left = run(records.clone(), config.clone(), Request::Themes, false).unwrap();
        let right = run(records, config, Request::Themes, false).unwrap();
        assert_eq!(mcp_json::stringify(&left), mcp_json::stringify(&right));
    }

    #[test]
    fn title_and_full_have_distinct_input_sizes() {
        let records = fixture();
        let title = run(records.clone(), Config::new(Algorithm::APlus, InputMode::Title), Request::Themes, false).unwrap();
        let full = run(records, Config::new(Algorithm::APlus, InputMode::Full), Request::Themes, false).unwrap();
        let bytes = |v: &Value| v.get("stats").and_then(|s| s.get("input_bytes")).and_then(|n| match n { Value::Number(n) => n.parse::<usize>().ok(), _ => None }).unwrap();
        assert!(bytes(&full) > bytes(&title));
    }

    #[test]
    fn empty_and_single_record_do_not_panic() {
        let empty = run(Vec::new(), Config::new(Algorithm::APlusPlus, InputMode::Full), Request::Themes, false).unwrap();
        assert_eq!(empty.get("records"), Some(&Value::Number("0".into())));
        let one = run(vec![ThemeRecord { id: "one".into(), plane: "long_term".into(), title: "one".into(), content: None }], Config::new(Algorithm::APlus, InputMode::Title), Request::Themes, false).unwrap();
        assert_eq!(one.get("records"), Some(&Value::Number("1".into())));
    }

    fn cluster_list(value: &Value) -> Vec<(String, Vec<String>)> {
        let clusters = match value.get("clusters") { Some(Value::Array(items)) => items, _ => panic!("no clusters") };
        clusters.iter().map(|cluster| {
            let phrase = match cluster.get("phrase") { Some(Value::String(s)) => s.clone(), _ => panic!("no phrase") };
            let members = match cluster.get("members") { Some(Value::Array(items)) => items, _ => panic!("no members") };
            let ids = members.iter().map(|m| match m.get("id") { Some(Value::String(s)) => s.clone(), _ => panic!("no id") }).collect();
            (phrase, ids)
        }).collect()
    }

    fn cluster_ids(value: &Value) -> Vec<(String, Vec<String>)> {
        let clusters = match value.get("clusters") { Some(Value::Array(items)) => items, _ => panic!("no clusters") };
        clusters.iter().map(|cluster| {
            let id = match cluster.get("id") { Some(Value::String(s)) => s.clone(), _ => panic!("cluster has no id") };
            let members = match cluster.get("members") { Some(Value::Array(items)) => items, _ => panic!("no members") };
            let ids = members.iter().map(|m| match m.get("id") { Some(Value::String(s)) => s.clone(), _ => panic!("no id") }).collect();
            (id, ids)
        }).collect()
    }

    /// Overlap is a budget, not a suggestion. Two defects made it advisory:
    /// the cap was checked with a loop that only broke out of itself, so a block
    /// over budget was emitted anyway, and every *accepted* candidate spent the
    /// budget even when it was later dropped for a duplicate label, so records
    /// ended up listed as used by blocks nobody could see. With the budget at one
    /// the emitted blocks must be disjoint.
    #[test]
    fn overlap_budget_is_enforced_on_emitted_clusters() {
        let mut records = Vec::new();
        for (topic, titles) in [
            ("alpha", ["alpha one", "alpha two", "alpha three", "alpha four"]),
            ("beta", ["beta one", "beta two", "beta three", "beta four"]),
            ("gamma", ["gamma one", "gamma two", "gamma three", "gamma four"]),
        ] {
            for (i, title) in titles.iter().enumerate() {
                records.push(ThemeRecord { id: format!("{topic}{i}"), plane: "long_term".into(), title: (*title).to_string(), content: None });
            }
        }
        for algorithm in [Algorithm::APlus, Algorithm::APlusPlus] {
            let config = Config { rank: 6, neighbors: 4, similarity: 0.2, min_cluster: 2, max_overlap: 1, ..Config::new(algorithm, InputMode::Title) };
            let value = run(records.clone(), config, Request::Themes, false).unwrap();
            let clusters = cluster_list(&value);
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            for (phrase, members) in &clusters {
                for id in members { *seen.entry(id.clone()).or_insert(0) += 1; }
                let _ = phrase;
            }
            for (id, count) in &seen {
                assert!(*count <= 1, "{algorithm:?}: record {id} appears in {count} clusters with max_overlap=1");
            }
        }
    }

    /// A cluster id has to survive the round trip a reader actually performs:
    /// copy it from `memory themes`, pass it to `theme-members --cluster`, get
    /// that same block back.
    #[test]
    fn cluster_selector_returns_the_listed_block() {
        let mut records = Vec::new();
        for (topic, titles) in [
            ("alpha", ["alpha bridge one", "alpha bridge two", "alpha bridge three"]),
            ("beta", ["beta cache one", "beta cache two", "beta cache three"]),
        ] {
            for (i, title) in titles.iter().enumerate() {
                records.push(ThemeRecord { id: format!("{topic}{i}"), plane: "long_term".into(), title: (*title).to_string(), content: None });
            }
        }
        let config = Config { rank: 8, neighbors: 4, similarity: 0.2, min_cluster: 2, ..Config::new(Algorithm::APlus, InputMode::Title) };
        let themes = run(records.clone(), config.clone(), Request::Themes, false).unwrap();
        let listed = cluster_ids(&themes);
        assert!(!listed.is_empty(), "fixture produced no clusters to select");
        for (id, members) in listed {
            let found = run(records.clone(), config.clone(), Request::ClusterMembers { cluster: &id }, false).unwrap();
            let selected = cluster_ids(&found);
            assert_eq!(selected.len(), 1, "cluster {id} did not resolve to exactly one block");
            assert_eq!(selected[0].0, id);
            let mut left = selected[0].1.clone(); left.sort();
            let mut right = members.clone(); right.sort();
            assert_eq!(left, right, "cluster {id} returned different members than the listing");
        }
        // An id from another configuration must say so rather than return nothing.
        let other = Config { rank: 8, neighbors: 4, similarity: 0.2, min_cluster: 2, ..Config::new(Algorithm::APlusPlus, InputMode::Title) };
        let missing = run(records, other, Request::ClusterMembers { cluster: "theme-000000000000" }, false);
        assert!(missing.is_err(), "unknown cluster id was accepted");
    }

    /// `2026`、`v1`、`1234` are counters and timestamps, not themes.
    #[test]
    fn numeric_only_terms_never_become_labels() {
        let records: Vec<ThemeRecord> = ["v1", "2026", "1234", "42"]
            .iter()
            .enumerate()
            .map(|(i, title)| ThemeRecord { id: format!("n{i}"), plane: "long_term".into(), title: (*title).to_string(), content: None })
            .collect();
        let config = Config { rank: 4, neighbors: 2, similarity: 0.0, min_cluster: 2, ..Config::new(Algorithm::APlus, InputMode::Title) };
        let value = run(records, config, Request::Themes, false).unwrap();
        for (phrase, _) in cluster_list(&value) {
            for term in phrase.split('·') {
                assert!(has_word_body(term), "numeric-only term `{term}` leaked into label `{phrase}`");
            }
        }
    }

    /// A label must be a real span of the titles it summarises. The sliding-window
    /// candidate generator used to emit slices of one word as separate keywords
    /// (`境变·变量·环境` for `环境变量`).
    #[test]
    fn phrase_terms_are_whole_words_not_slices() {
        let titles = [
            "环境变量与库根：程序在哪库就在哪",
            "环境变量与包装脚本：三个wrapper坑",
            "环境变量与构建：别把系统搜索当能力",
            "环境变量与安装：装进usr bin才在PATH里",
            "剪贴板卡顿：一次写入唤醒七个监听者",
            "剪贴板卡顿第二轮：ZRAM增长与GC停顿",
            "剪贴板卡顿取证：日志洪流与访问模式",
            "割草策略第一步：范围与验收",
            "割草策略第二步：回滚与恢复",
        ];
        let docs: Vec<Doc> = titles.iter().enumerate().map(|(i, title)| Doc {
            id: format!("e{i}"),
            plane: "long_term".into(),
            title: (*title).to_string(),
            input: (*title).to_string(),
        }).collect();
        let members: Vec<usize> = (0..4).collect();
        let (phrase, coverage) = phrase_for(&members, &docs);
        assert!(coverage > 0.0, "no phrase for members: {phrase}");
        for term in phrase.split('·') {
            assert!(term.chars().count() >= 2, "one-character fragment `{term}` in {phrase}");
        }
        // `环境变量` must not be split into three mutually overlapping slices.
        let terms: Vec<&str> = phrase.split('·').collect();
        assert!(terms.len() <= 2, "too many terms for one word: {phrase}");
        assert!(phrase.contains("环境"), "expected the shared word in {phrase}");
        for term in &terms {
            let chars: Vec<char> = term.chars().collect();
            for other in &terms {
                if term == other { continue; }
                let other_chars: Vec<char> = other.chars().collect();
                let shares_run = chars.windows(2).any(|a| other_chars.windows(2).any(|b| a == b));
                assert!(!shares_run, "`{term}` and `{other}` are slices of the same span: {phrase}");
            }
        }
    }

    /// Seeding a candidate from every document used to emit the same records
    /// several times under near-identical labels. Two clusters may overlap by a
    /// record or two, but not by most of the smaller cluster.
    #[test]
    fn overlapping_clusters_stay_a_minority() {
        let topics = [
            ("路径", "路径与内容互证的复原要点"),
            ("路径", "readlink伪装必须回原始请求路径"),
            ("路径", "伪造 /proc 视图：路径、dev、inode 必须三者自洽"),
            ("路径", "泛化重构把已验证路径弄丢的三个回归"),
            ("缓存", "高频路径上的锁比竞态更危险：删缓存而不是加锁"),
            ("缓存", "缓存预热固化旧状态的事故"),
            ("缓存", "缓存失效的判据要能被观测到"),
        ];
        let records: Vec<ThemeRecord> = topics.iter().enumerate().map(|(i, (_, title))| ThemeRecord {
            id: format!("o{i}"),
            plane: "long_term".into(),
            title: (*title).to_string(),
            content: None,
        }).collect();
        let config = Config { rank: 8, neighbors: 4, similarity: 0.2, min_cluster: 2, ..Config::new(Algorithm::APlus, InputMode::Title) };
        let value = run(records, config, Request::Themes, false).unwrap();
        let clusters = cluster_list(&value);
        for (i, (_, left)) in clusters.iter().enumerate() {
            for (j, (_, right)) in clusters.iter().enumerate() {
                if i >= j { continue; }
                let shared = left.iter().filter(|id| right.contains(id)).count();
                let smaller = left.len().min(right.len());
                assert!(shared * 2 < smaller, "clusters {i} and {j} share {shared} of {smaller} records");
            }
        }
    }

    /// Full-text input must still rank records apart. When the vectors collapse,
    /// every score lands on the same value and search returns whatever record the
    /// tie-break happens to pick.
    #[test]
    fn full_input_search_keeps_scores_apart() {
        let topics = [
            ("移远学院学分：总学分与可用学分在不同接口", "学分 接口 门槛 课时 发放 记录 状态"),
            ("移远学院微课学分：每门课时只发一次", "学分 课时 门课 发放 实测 确证 记录"),
            ("移远学院学分逆向：门槛与时长的关系", "学分 逆向 门槛 时长 接口 模拟 请求"),
            ("剪贴板卡顿：一次写入唤醒七个监听者", "剪贴板 卡顿 写入 监听 唤醒 日志 排查"),
            ("剪贴板卡顿第二轮取证", "剪贴板 卡顿 取证 ZRAM 增长 停顿 日志"),
            ("面板写入：两次写入的现场记录", "面板 写入 记录 现场 编号 时间"),
            ("本地部署验证记录", "部署 验证 记录 输出 时间 结果"),
            ("attach 自检临时记录", "自检 附件 临时 记录 输出 结果"),
        ];
        // The collapse only shows up with a realistic amount of boilerplate, so
        // pad the fixture with 120 unrelated records like a real library has.
        let mut records: Vec<ThemeRecord> = topics.iter().enumerate().map(|(i, (title, body))| ThemeRecord {
            id: format!("s{i}"),
            plane: "long_term".into(),
            title: (*title).to_string(),
            content: Some((*body).to_string()),
        }).collect();
        for i in 0..120 {
            records.push(ThemeRecord {
                id: format!("pad{i}"),
                plane: "long_term".into(),
                title: format!("杂项记录 {i}：一次排查过程的记录与结论"),
                content: Some(format!("本次排查记录了过程、结论、证据与后续动作，编号 {i}，并附上相关日志与验证输出。")),
            });
        }
        for algorithm in [Algorithm::APlus, Algorithm::APlusPlus] {
            let config = Config { rank: 8, neighbors: 4, similarity: 0.2, ..Config::new(algorithm, InputMode::Full) };
            let value = run(records.clone(), config, Request::Search { query: "移远学院学分", limit: 5 }, false).unwrap();
            let items = match value.get("items") { Some(Value::Array(items)) => items, _ => panic!("no items") };
            assert!(items.len() >= 3, "search returned {} items", items.len());
            let scores: Vec<f64> = items.iter().map(|item| match item.get("score") {
                Some(Value::Number(n)) => n.parse().unwrap(),
                _ => panic!("no score"),
            }).collect();
            let spread = scores.iter().cloned().fold(f64::MIN, f64::max) - scores.iter().cloned().fold(f64::MAX, f64::min);
            assert!(spread > 0.05, "{algorithm:?} full-text scores collapsed: spread={spread:.6} scores={scores:?}");
            let top = match items[0].get("title") { Some(Value::String(s)) => s.clone(), _ => panic!("no title") };
            assert!(top.contains("学分"), "{algorithm:?} full-text search ranked `{top}` first");
        }
    }

    /// The CLI defaults are the configuration the four-way evaluation measured.
    /// Changing them silently would make the recorded numbers describe a build
    /// nobody ships.
    #[test]
    fn cli_defaults_match_the_evaluated_configuration() {
        let config = Config::new(Algorithm::APlus, InputMode::Title);
        assert_eq!(config.rank, 64, "rank default drifted from the evaluated value");
        assert_eq!(config.neighbors, 12, "neighbors default drifted from the evaluated value");
        assert!((config.similarity - 0.50).abs() < 1e-9, "similarity default drifted from the evaluated value");
        assert!((config.lexical_weight - 0.35).abs() < 1e-9, "lexical weight default drifted from the evaluated value");
        assert_eq!(config.min_cluster, 3);
        assert_eq!(config.iterations, 12);
    }

    /// Three clearly separate topics, nine records. Whatever the algorithm or the
    /// input mode, the result must not merge two topics into one block.
    #[test]
    fn synthetic_gold_keeps_topics_apart() {
        let topics: [(&str, [&str; 3]); 3] = [
            ("割草", ["割草策略第一步：范围与验收", "割草策略第二步：回滚与恢复", "割草策略收益核算"]),
            ("语料", ["语料压缩的九步方法", "语料压缩边界与禁止项", "语料压缩回归清单"]),
            ("按键", ["按键映射表设计", "按键映射冲突处理", "按键映射回滚方案"]),
        ];
        let mut records = Vec::new();
        for (topic, titles) in topics {
            for (i, title) in titles.iter().enumerate() {
                records.push(ThemeRecord {
                    id: format!("{topic}{i}"),
                    plane: "long_term".into(),
                    title: (*title).to_string(),
                    content: Some(format!("{title}。{topic}相关的过程、证据与结论，第{i}条。")),
                });
            }
        }
        for algorithm in [Algorithm::APlus, Algorithm::APlusPlus] {
            for input in [InputMode::Title, InputMode::Full] {
                let config = Config { rank: 6, neighbors: 4, similarity: 0.05, min_cluster: 2, ..Config::new(algorithm, input) };
                let value = run(records.clone(), config, Request::Themes, false).unwrap();
                for (phrase, members) in cluster_list(&value) {
                    let mut seen: Vec<String> = members.iter().map(|id| id.chars().take_while(|c| c.is_alphabetic()).collect()).collect();
                    seen.sort(); seen.dedup();
                    assert_eq!(seen.len(), 1, "{algorithm:?}/{input:?} merged topics in 「{phrase}」: {members:?}");
                }
            }
        }
    }

    /// Read as a list, two blocks with the same label look like a bug even when
    /// their member sets differ.
    #[test]
    fn phrases_are_unique_across_clusters() {
        let records: Vec<ThemeRecord> = (0..6).map(|i| ThemeRecord {
            id: format!("d{i}"),
            plane: "long_term".into(),
            title: format!("记忆库整理 2026-11-{}：核验后无新增改动", 10 + i),
            content: None,
        }).collect();
        let config = Config { rank: 8, neighbors: 3, similarity: 0.2, ..Config::new(Algorithm::APlus, InputMode::Title) };
        let value = run(records, config, Request::Themes, false).unwrap();
        let clusters = cluster_list(&value);
        let mut phrases: Vec<String> = clusters.iter().map(|(phrase, _)| phrase.clone()).collect();
        let total = phrases.len();
        phrases.sort();
        phrases.dedup();
        assert_eq!(phrases.len(), total, "duplicate phrases");
    }
}
