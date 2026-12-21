//! Ranks functions by the words they share with a sentence.

use crate::extract::Function;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

const COMMON: [&str; 20] = ["a", "an", "and", "are", "as", "at", "by", "for", "from", "in", "into", "is", "it", "of", "on", "or", "that", "the", "to", "with"];
/// A word in the name says more than one in the body.
const NAME_WEIGHT: f32 = 8.0;

/// Positions in `functions` of those sharing words with `text`, best first (BM25).
pub fn rank(text: &str, functions: &[&Function]) -> Vec<usize> {
    let query: HashSet<String> = words(text).collect();
    let docs: Vec<(HashMap<String, f32>, f32)> = functions
        .par_iter()
        .map(|function| {
            let mut counts = HashMap::new();
            let mut length = 0.0;
            for (word, weight) in words(&function.code).map(|word| (word, 1.0)).chain(words(&function.name).map(|word| (word, NAME_WEIGHT))) {
                length += weight;
                if query.contains(&word) {
                    *counts.entry(word).or_insert(0.0) += weight;
                }
            }
            (counts, length)
        })
        .collect();
    let average = docs.iter().map(|(_, length)| length).sum::<f32>() / docs.len().max(1) as f32;
    let rarity: HashMap<&String, f32> = query
        .iter()
        .map(|word| {
            let having = docs.iter().filter(|(counts, _)| counts.contains_key(word)).count() as f32;
            (word, (1.0 + (docs.len() as f32 - having + 0.5) / (having + 0.5)).ln())
        })
        .collect();
    let mut scored: Vec<(usize, f32)> = docs
        .iter()
        .enumerate()
        .map(|(at, (counts, length))| (at, counts.iter().map(|(word, count)| rarity[word] * count * 2.2 / (count + 1.2 * (0.25 + 0.75 * length / average))).sum()))
        .filter(|(_, score)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.into_iter().map(|(at, _)| at).collect()
}

/// `formatWeekdayLabel`, `format_weekday_label` and "format weekday labels" share all three words.
fn words(text: &str) -> impl Iterator<Item = String> {
    let mut out = vec![];
    let mut word = String::new();
    let mut after_lower = false;
    for c in text.chars().chain([' ']) {
        if (!c.is_alphanumeric() || (c.is_uppercase() && after_lower)) && !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        after_lower = c.is_lowercase() || c.is_numeric();
    }
    out.into_iter().filter(|word| word.len() > 1 && !COMMON.contains(&word.as_str())).map(|mut word| {
        if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
            word.pop();
        }
        word
    })
}

#[cfg(test)]
mod tests {
    use super::words;

    #[test]
    fn code_and_prose_split_into_the_same_words() {
        for text in ["formatWeekdayLabel", "format_weekday_label", "Format the weekday labels"] {
            assert_eq!(words(text).collect::<Vec<_>>(), ["format", "weekday", "label"]);
        }
    }
}
