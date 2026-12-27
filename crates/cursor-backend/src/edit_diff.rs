//! The unified-style diff an edit result carries, made the way Go made it:
//! a line diff through `go-diff`'s diff-match-patch, written as patches
//! (Go `computeEditDiff`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

const PATCH_MARGIN: usize = 4;
const MATCH_MAX_BITS: usize = 32;
const DIFF_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Delete,
    Insert,
    Equal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Diff<T> {
    op: Op,
    text: Vec<T>,
}

fn diff<T>(op: Op, text: &[T]) -> Diff<T>
where
    T: Clone,
{
    Diff {
        op,
        text: text.to_vec(),
    }
}

fn prefix_length<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn suffix_length<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    a.iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

/// Where `pattern` first occurs in `target`.
fn index_of<T: PartialEq>(target: &[T], pattern: &[T]) -> Option<usize> {
    if pattern.len() > target.len() {
        return None;
    }
    (0..=target.len() - pattern.len()).find(|&i| target[i..i + pattern.len()] == *pattern)
}

/// Where `pattern` first occurs in `target` at or after `from`.
fn index_from<T: PartialEq>(target: &[T], pattern: &[T], from: usize) -> Option<usize> {
    if from >= target.len() {
        return None;
    }
    index_of(&target[from..], pattern).map(|i| i + from)
}

fn main_diff<T: Clone + PartialEq>(
    text1: &[T],
    text2: &[T],
    deadline: Option<Instant>,
) -> Vec<Diff<T>> {
    if text1 == text2 {
        return if text1.is_empty() {
            Vec::new()
        } else {
            vec![diff(Op::Equal, text1)]
        };
    }
    let prefix = prefix_length(text1, text2);
    let (common_prefix, text1, text2) = (&text1[..prefix], &text1[prefix..], &text2[prefix..]);
    let suffix = suffix_length(text1, text2);
    let common_suffix = &text1[text1.len() - suffix..];
    let text1 = &text1[..text1.len() - suffix];
    let text2 = &text2[..text2.len() - suffix];

    let mut diffs = compute(text1, text2, deadline);
    if !common_prefix.is_empty() {
        diffs.insert(0, diff(Op::Equal, common_prefix));
    }
    if !common_suffix.is_empty() {
        diffs.push(diff(Op::Equal, common_suffix));
    }
    cleanup_merge(diffs)
}

fn compute<T: Clone + PartialEq>(
    text1: &[T],
    text2: &[T],
    deadline: Option<Instant>,
) -> Vec<Diff<T>> {
    if text1.is_empty() {
        return vec![diff(Op::Insert, text2)];
    }
    if text2.is_empty() {
        return vec![diff(Op::Delete, text1)];
    }
    let (long, short) = if text1.len() > text2.len() {
        (text1, text2)
    } else {
        (text2, text1)
    };
    if let Some(i) = index_of(long, short) {
        let op = if text1.len() > text2.len() {
            Op::Delete
        } else {
            Op::Insert
        };
        return vec![
            diff(op, &long[..i]),
            diff(Op::Equal, short),
            diff(op, &long[i + short.len()..]),
        ];
    }
    if short.len() == 1 {
        return vec![diff(Op::Delete, text1), diff(Op::Insert, text2)];
    }
    if let Some([text1_a, text1_b, text2_a, text2_b, middle]) = half_match(text1, text2) {
        let mut diffs = main_diff(&text1_a, &text2_a, deadline);
        diffs.push(diff(Op::Equal, &middle));
        diffs.extend(main_diff(&text1_b, &text2_b, deadline));
        return diffs;
    }
    bisect(text1, text2, deadline)
}

fn half_match<T: Clone + PartialEq>(text1: &[T], text2: &[T]) -> Option<[Vec<T>; 5]> {
    // The timeout is always set, so a half match is always allowed.
    let (long, short) = if text1.len() > text2.len() {
        (text1, text2)
    } else {
        (text2, text1)
    };
    if long.len() < 4 || short.len() * 2 < long.len() {
        return None;
    }
    let hm1 = half_match_at(long, short, long.len().div_ceil(4));
    let hm2 = half_match_at(long, short, long.len().div_ceil(2));
    let best = match (hm1, hm2) {
        (None, None) => return None,
        (Some(hm), None) | (None, Some(hm)) => hm,
        (Some(hm1), Some(hm2)) => {
            if hm1[4].len() > hm2[4].len() {
                hm1
            } else {
                hm2
            }
        }
    };
    if text1.len() > text2.len() {
        return Some(best);
    }
    let [a, b, c, d, e] = best;
    Some([c, d, a, b, e])
}

fn half_match_at<T: Clone + PartialEq>(long: &[T], short: &[T], i: usize) -> Option<[Vec<T>; 5]> {
    let seed = &long[i..i + long.len() / 4];
    let mut best_len = 0;
    let mut best: Option<[Vec<T>; 5]> = None;
    let mut from = 0;
    while let Some(j) = index_from(short, seed, from) {
        let prefix = prefix_length(&long[i..], &short[j..]);
        let suffix = suffix_length(&long[..i], &short[..j]);
        if best_len < suffix + prefix {
            let mut common = short[j - suffix..j].to_vec();
            common.extend_from_slice(&short[j..j + prefix]);
            best_len = common.len();
            best = Some([
                long[..i - suffix].to_vec(),
                long[i + prefix..].to_vec(),
                short[..j - suffix].to_vec(),
                short[j + prefix..].to_vec(),
                common,
            ]);
        }
        from = j + 1;
    }
    if best_len * 2 < long.len() {
        return None;
    }
    best
}

fn bisect<T: Clone + PartialEq>(
    text1: &[T],
    text2: &[T],
    deadline: Option<Instant>,
) -> Vec<Diff<T>> {
    let len1 = text1.len() as i64;
    let len2 = text2.len() as i64;
    let max_d = (len1 + len2 + 1) / 2;
    let offset = max_d;
    let length = (2 * max_d) as usize;
    let mut v1 = vec![-1i64; length];
    let mut v2 = vec![-1i64; length];
    v1[(offset + 1) as usize] = 0;
    v2[(offset + 1) as usize] = 0;
    let delta = len1 - len2;
    // An odd total makes the front path meet the reverse one.
    let front = delta % 2 != 0;
    let (mut k1start, mut k1end, mut k2start, mut k2end) = (0i64, 0i64, 0i64, 0i64);
    let split = |x: i64, y: i64| {
        let (x, y) = (x as usize, y as usize);
        let mut diffs = main_diff(&text1[..x], &text2[..y], deadline);
        diffs.extend(main_diff(&text1[x..], &text2[y..], deadline));
        diffs
    };
    for d in 0..max_d {
        if d % 16 == 0 && deadline.is_some_and(|deadline| Instant::now() > deadline) {
            break;
        }
        let mut k1 = -d + k1start;
        while k1 <= d - k1end {
            let k1_offset = offset + k1;
            let mut x1 = if k1 == -d
                || (k1 != d && v1[(k1_offset - 1) as usize] < v1[(k1_offset + 1) as usize])
            {
                v1[(k1_offset + 1) as usize]
            } else {
                v1[(k1_offset - 1) as usize] + 1
            };
            let mut y1 = x1 - k1;
            while x1 < len1 && y1 < len2 && text1[x1 as usize] == text2[y1 as usize] {
                x1 += 1;
                y1 += 1;
            }
            v1[k1_offset as usize] = x1;
            if x1 > len1 {
                k1end += 2;
            } else if y1 > len2 {
                k1start += 2;
            } else if front {
                let k2_offset = offset + delta - k1;
                if k2_offset >= 0 && (k2_offset as usize) < length && v2[k2_offset as usize] != -1 {
                    let x2 = len1 - v2[k2_offset as usize];
                    if x1 >= x2 {
                        return split(x1, y1);
                    }
                }
            }
            k1 += 2;
        }
        let mut k2 = -d + k2start;
        while k2 <= d - k2end {
            let k2_offset = offset + k2;
            let mut x2 = if k2 == -d
                || (k2 != d && v2[(k2_offset - 1) as usize] < v2[(k2_offset + 1) as usize])
            {
                v2[(k2_offset + 1) as usize]
            } else {
                v2[(k2_offset - 1) as usize] + 1
            };
            let mut y2 = x2 - k2;
            while x2 < len1
                && y2 < len2
                && text1[(len1 - x2 - 1) as usize] == text2[(len2 - y2 - 1) as usize]
            {
                x2 += 1;
                y2 += 1;
            }
            v2[k2_offset as usize] = x2;
            if x2 > len1 {
                k2end += 2;
            } else if y2 > len2 {
                k2start += 2;
            } else if !front {
                let k1_offset = offset + delta - k2;
                if k1_offset >= 0 && (k1_offset as usize) < length && v1[k1_offset as usize] != -1 {
                    let x1 = v1[k1_offset as usize];
                    let y1 = offset + x1 - k1_offset;
                    x2 = len1 - x2;
                    if x1 >= x2 {
                        return split(x1, y1);
                    }
                }
            }
            k2 += 2;
        }
    }
    vec![diff(Op::Delete, text1), diff(Op::Insert, text2)]
}

/// Merges neighbouring edits and moves them across equalities where that
/// removes one.
fn cleanup_merge<T: Clone + PartialEq>(mut diffs: Vec<Diff<T>>) -> Vec<Diff<T>> {
    diffs.push(diff(Op::Equal, &[]));
    let mut pointer = 0usize;
    let mut count_delete = 0usize;
    let mut count_insert = 0usize;
    let mut text_delete: Vec<T> = Vec::new();
    let mut text_insert: Vec<T> = Vec::new();
    while pointer < diffs.len() {
        match diffs[pointer].op {
            Op::Insert => {
                count_insert += 1;
                text_insert.extend_from_slice(&diffs[pointer].text);
                pointer += 1;
            }
            Op::Delete => {
                count_delete += 1;
                text_delete.extend_from_slice(&diffs[pointer].text);
                pointer += 1;
            }
            Op::Equal => {
                if count_delete + count_insert > 1 {
                    if count_delete != 0 && count_insert != 0 {
                        let common = prefix_length(&text_insert, &text_delete);
                        if common != 0 {
                            let x = pointer - count_delete - count_insert;
                            if x > 0 && diffs[x - 1].op == Op::Equal {
                                let add = text_insert[..common].to_vec();
                                diffs[x - 1].text.extend(add);
                            } else {
                                diffs.insert(0, diff(Op::Equal, &text_insert[..common]));
                                pointer += 1;
                            }
                            text_insert.drain(..common);
                            text_delete.drain(..common);
                        }
                        let common = suffix_length(&text_insert, &text_delete);
                        if common != 0 {
                            let insert_index = text_insert.len() - common;
                            let delete_index = text_delete.len() - common;
                            let mut moved = text_insert[insert_index..].to_vec();
                            moved.extend_from_slice(&diffs[pointer].text);
                            diffs[pointer].text = moved;
                            text_insert.truncate(insert_index);
                            text_delete.truncate(delete_index);
                        }
                    }
                    let start = pointer - count_delete - count_insert;
                    let replacement: Vec<Diff<T>> = if count_delete == 0 {
                        vec![diff(Op::Insert, &text_insert)]
                    } else if count_insert == 0 {
                        vec![diff(Op::Delete, &text_delete)]
                    } else {
                        vec![
                            diff(Op::Delete, &text_delete),
                            diff(Op::Insert, &text_insert),
                        ]
                    };
                    diffs.splice(start..start + count_delete + count_insert, replacement);
                    pointer = start + 1;
                    if count_delete != 0 {
                        pointer += 1;
                    }
                    if count_insert != 0 {
                        pointer += 1;
                    }
                } else if pointer != 0 && diffs[pointer - 1].op == Op::Equal {
                    let text = std::mem::take(&mut diffs[pointer].text);
                    diffs[pointer - 1].text.extend(text);
                    diffs.remove(pointer);
                } else {
                    pointer += 1;
                }
                count_insert = 0;
                count_delete = 0;
                text_delete.clear();
                text_insert.clear();
            }
        }
    }
    if diffs.last().is_some_and(|last| last.text.is_empty()) {
        diffs.pop();
    }

    // A lone edit between two equalities can slide over one of them.
    let mut changes = false;
    let mut pointer = 1usize;
    while pointer + 1 < diffs.len() {
        if diffs[pointer - 1].op == Op::Equal && diffs[pointer + 1].op == Op::Equal {
            if diffs[pointer].text.ends_with(&diffs[pointer - 1].text) {
                let previous = diffs[pointer - 1].text.clone();
                let keep = diffs[pointer].text.len() - previous.len();
                let mut shifted = previous.clone();
                shifted.extend_from_slice(&diffs[pointer].text[..keep]);
                diffs[pointer].text = shifted;
                let mut next = previous;
                next.extend_from_slice(&diffs[pointer + 1].text);
                diffs[pointer + 1].text = next;
                diffs.remove(pointer - 1);
                changes = true;
            } else if diffs[pointer].text.starts_with(&diffs[pointer + 1].text) {
                let next = diffs[pointer + 1].text.clone();
                diffs[pointer - 1].text.extend_from_slice(&next);
                let mut shifted = diffs[pointer].text[next.len()..].to_vec();
                shifted.extend_from_slice(&next);
                diffs[pointer].text = shifted;
                diffs.remove(pointer + 1);
                changes = true;
            }
        }
        pointer += 1;
    }
    if changes {
        return cleanup_merge(diffs);
    }
    diffs
}

/// Splits a text into lines, each a number: the same line is the same number.
/// Returns the numbered texts and the lines by number (the first is unused).
fn lines_to_numbers<'a>(text1: &'a str, text2: &'a str) -> (Vec<u32>, Vec<u32>, Vec<&'a [u8]>) {
    let mut lines: Vec<&[u8]> = vec![&[]];
    let mut seen: HashMap<&[u8], u32> = HashMap::new();
    let mut munge = |text: &'a str| {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut start = 0;
        while start < bytes.len() {
            let end = bytes[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |at| start + at + 1);
            let line = &bytes[start..end];
            start = end;
            let number = *seen.entry(line).or_insert_with(|| {
                lines.push(line);
                (lines.len() - 1) as u32
            });
            out.push(number);
        }
        out
    };
    let first = munge(text1);
    let second = munge(text2);
    (first, second, lines)
}

fn numbers_to_lines(diffs: Vec<Diff<u32>>, lines: &[&[u8]]) -> Vec<Diff<u8>> {
    diffs
        .into_iter()
        .map(|d| Diff {
            op: d.op,
            text: d
                .text
                .iter()
                .flat_map(|&n| lines[n as usize].iter().copied())
                .collect(),
        })
        .collect()
}

fn count_lines(text: &[u8]) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut count = text.iter().filter(|&&b| b == b'\n').count() as i32;
    if !text.ends_with(b"\n") {
        count += 1;
    }
    count
}

struct Patch {
    diffs: Vec<Diff<u8>>,
    start1: usize,
    start2: usize,
    length1: usize,
    length2: usize,
}

fn add_context(mut patch: Patch, text: &[u8]) -> Patch {
    if text.is_empty() {
        return patch;
    }
    let mut pattern = &text[patch.start2..patch.start2 + patch.length1];
    let mut padding = 0;
    // Widen the pattern until it is found once.
    while index_of(text, pattern) != last_index_of(text, pattern)
        && pattern.len() < MATCH_MAX_BITS - 2 * PATCH_MARGIN
    {
        padding += PATCH_MARGIN;
        let start = patch.start2.saturating_sub(padding);
        let end = text.len().min(patch.start2 + patch.length1 + padding);
        pattern = &text[start..end];
    }
    padding += PATCH_MARGIN;
    let prefix = &text[patch.start2.saturating_sub(padding)..patch.start2];
    if !prefix.is_empty() {
        patch.diffs.insert(0, diff(Op::Equal, prefix));
    }
    let suffix =
        &text[patch.start2 + patch.length1..text.len().min(patch.start2 + patch.length1 + padding)];
    if !suffix.is_empty() {
        patch.diffs.push(diff(Op::Equal, suffix));
    }
    patch.start1 -= prefix.len();
    patch.start2 -= prefix.len();
    patch.length1 += prefix.len() + suffix.len();
    patch.length2 += prefix.len() + suffix.len();
    patch
}

fn last_index_of<T: PartialEq>(target: &[T], pattern: &[T]) -> Option<usize> {
    if pattern.len() > target.len() {
        return None;
    }
    (0..=target.len() - pattern.len())
        .rev()
        .find(|&i| target[i..i + pattern.len()] == *pattern)
}

fn make_patches(text1: &[u8], diffs: &[Diff<u8>]) -> Vec<Patch> {
    let mut patches = Vec::new();
    if diffs.is_empty() {
        return patches;
    }
    let new_patch = || Patch {
        diffs: Vec::new(),
        start1: 0,
        start2: 0,
        length1: 0,
        length2: 0,
    };
    let mut patch = new_patch();
    let mut count1 = 0;
    let mut count2 = 0;
    let mut prepatch = text1.to_vec();
    let mut postpatch = text1.to_vec();
    for (i, d) in diffs.iter().enumerate() {
        if patch.diffs.is_empty() && d.op != Op::Equal {
            patch.start1 = count1;
            patch.start2 = count2;
        }
        match d.op {
            Op::Insert => {
                patch.diffs.push(d.clone());
                patch.length2 += d.text.len();
                postpatch.splice(count2..count2, d.text.iter().copied());
            }
            Op::Delete => {
                patch.length1 += d.text.len();
                patch.diffs.push(d.clone());
                postpatch.drain(count2..count2 + d.text.len());
            }
            Op::Equal => {
                if d.text.len() <= 2 * PATCH_MARGIN
                    && !patch.diffs.is_empty()
                    && i != diffs.len() - 1
                {
                    patch.diffs.push(d.clone());
                    patch.length1 += d.text.len();
                    patch.length2 += d.text.len();
                }
                if d.text.len() >= 2 * PATCH_MARGIN && !patch.diffs.is_empty() {
                    patches.push(add_context(
                        std::mem::replace(&mut patch, new_patch()),
                        &prepatch,
                    ));
                    prepatch = postpatch.clone();
                    count1 = count2;
                }
            }
        }
        if d.op != Op::Insert {
            count1 += d.text.len();
        }
        if d.op != Op::Delete {
            count2 += d.text.len();
        }
    }
    if !patch.diffs.is_empty() {
        patches.push(add_context(patch, &prepatch));
    }
    patches
}

/// Go `url.QueryEscape` with spaces written as is, then the characters
/// diff-match-patch leaves unescaped put back.
fn escape(text: &[u8], out: &mut String) {
    for &byte in text {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push(' '),
            // The characters the patch format keeps readable.
            b'!' | b'\'' | b'(' | b')' | b';' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+'
            | b'$' | b',' | b'#' | b'*' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
}

fn coordinates(start: usize, length: usize) -> String {
    match length {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{length}", start + 1),
    }
}

fn patch_text(patches: &[Patch]) -> String {
    let mut out = String::new();
    for patch in patches {
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            coordinates(patch.start1, patch.length1),
            coordinates(patch.start2, patch.length2)
        ));
        for d in &patch.diffs {
            out.push(match d.op {
                Op::Insert => '+',
                Op::Delete => '-',
                Op::Equal => ' ',
            });
            escape(&d.text, &mut out);
            out.push('\n');
        }
    }
    out
}

/// The patch text from `before` to `after`, and how many lines were added and
/// removed.
pub fn compute_edit_diff(before: &str, after: &str) -> (String, i32, i32) {
    let (numbers1, numbers2, lines) = lines_to_numbers(before, after);
    let diffs = main_diff(&numbers1, &numbers2, Some(Instant::now() + DIFF_TIMEOUT));
    let diffs = numbers_to_lines(diffs, &lines);
    let mut added = 0;
    let mut removed = 0;
    for d in &diffs {
        match d.op {
            Op::Insert => added += count_lines(&d.text),
            Op::Delete => removed += count_lines(&d.text),
            Op::Equal => {}
        }
    }
    let patches = make_patches(before.as_bytes(), &diffs);
    (patch_text(&patches), added, removed)
}
