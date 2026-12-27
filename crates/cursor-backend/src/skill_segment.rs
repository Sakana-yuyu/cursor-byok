//! Chinese word splitting as Go's `jiebago` does it, with the small
//! dictionary of skill words: dictionary route first, then a hidden Markov
//! model for runs of characters the dictionary does not know.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

/// Words of the domain, one `word frequency tag` per line.
const DICTIONARY: &str = include_str!("skill_dict.txt");
/// The emission table of the model: `state hex-codepoint log-probability`.
const EMISSIONS: &str = include_str!("skill_hmm_emit.txt");

const MIN_FLOAT: f64 = -3.14e100;
const STATES: [u8; 4] = *b"BMES";

struct Dictionary {
    log_total: f64,
    freq: HashMap<String, f64>,
}

impl Dictionary {
    fn load(text: &str) -> Dictionary {
        let mut freq: HashMap<String, f64> = HashMap::new();
        let mut total = 0.0;
        let mut frequency = 0.0;
        for line in text.lines() {
            let fields: Vec<&str> = line.split(' ').collect();
            let word = fields[0].replacen('\u{feff}', "", 1).trim().to_owned();
            if fields.len() > 1 {
                match fields[1].parse::<f64>() {
                    Ok(value) => frequency = value,
                    Err(_) => break,
                }
            }
            freq.insert(word.clone(), frequency);
            total += frequency;
            let chars: Vec<char> = word.chars().collect();
            for i in 0..chars.len() {
                let prefix: String = chars[..=i].iter().collect();
                freq.entry(prefix).or_insert(0.0);
            }
        }
        Dictionary {
            log_total: total.ln(),
            freq,
        }
    }
}

struct Model {
    emit: HashMap<u8, HashMap<char, f64>>,
}

fn dictionary() -> &'static Dictionary {
    static DICT: OnceLock<Dictionary> = OnceLock::new();
    DICT.get_or_init(|| Dictionary::load(DICTIONARY))
}

fn model() -> &'static Model {
    static MODEL: OnceLock<Model> = OnceLock::new();
    MODEL.get_or_init(|| {
        let mut emit: HashMap<u8, HashMap<char, f64>> = HashMap::new();
        for line in EMISSIONS.lines() {
            let mut parts = line.split(' ');
            let (Some(state), Some(code), Some(value)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(code), Ok(value)) = (u32::from_str_radix(code, 16), value.parse::<f64>())
            else {
                continue;
            };
            if let Some(c) = char::from_u32(code) {
                emit.entry(state.as_bytes()[0])
                    .or_default()
                    .insert(c, value);
            }
        }
        Model { emit }
    })
}

fn prob_start(state: u8) -> f64 {
    match state {
        b'B' => -0.26268660809250016,
        b'S' => -1.4652633398537678,
        _ => -3.14e+100,
    }
}

fn prev_states(state: u8) -> [u8; 2] {
    match state {
        b'B' => *b"ES",
        b'M' => *b"MB",
        b'S' => *b"SE",
        _ => *b"BM",
    }
}

fn prob_trans(from: u8, to: u8) -> Option<f64> {
    Some(match (from, to) {
        (b'B', b'E') => -0.510825623765990,
        (b'B', b'M') => -0.916290731874155,
        (b'E', b'B') => -0.5897149736854513,
        (b'E', b'S') => -0.8085250474669937,
        (b'M', b'E') => -0.33344856811948514,
        (b'M', b'M') => -1.2603623820268226,
        (b'S', b'B') => -0.7211965654669841,
        (b'S', b'S') => -0.6658631448798212,
        _ => return None,
    })
}

/// The more likely of two states; on a tie the larger state letter.
fn better(a: (f64, u8), b: (f64, u8)) -> (f64, u8) {
    if a.0 > b.0 || (a.0 == b.0 && a.1 > b.1) {
        a
    } else {
        b
    }
}

fn viterbi(obs: &[char]) -> Vec<u8> {
    let model = model();
    let emission = |state: u8, c: char| {
        model
            .emit
            .get(&state)
            .and_then(|table| table.get(&c))
            .copied()
            .unwrap_or(MIN_FLOAT)
    };
    let mut path: HashMap<u8, Vec<u8>> = HashMap::new();
    let mut previous: HashMap<u8, f64> = HashMap::new();
    for &state in &STATES {
        previous.insert(state, emission(state, obs[0]) + prob_start(state));
        path.insert(state, vec![state]);
    }
    for &c in &obs[1..] {
        let mut next_path = HashMap::new();
        let mut current = HashMap::new();
        for &state in &STATES {
            let emitted = emission(state, c);
            let mut best: Option<(f64, u8)> = None;
            for from in prev_states(state) {
                let trans = prob_trans(from, state).unwrap_or(MIN_FLOAT);
                let candidate = (previous[&from] + trans + emitted, from);
                best = Some(best.map_or(candidate, |b| better(b, candidate)));
            }
            let (prob, from) = best.expect("two predecessors");
            current.insert(state, prob);
            let mut route = path[&from].clone();
            route.push(state);
            next_path.insert(state, route);
        }
        path = next_path;
        previous = current;
    }
    let (_, state) = better((previous[&b'E'], b'E'), (previous[&b'S'], b'S'));
    path.remove(&state).expect("state has a path")
}

fn cut_han(sentence: &str, out: &mut Vec<String>) {
    let chars: Vec<char> = sentence.chars().collect();
    let positions = viterbi(&chars);
    let (mut begin, mut next) = (0, 0);
    for (i, &c) in chars.iter().enumerate() {
        match positions[i] {
            b'B' => begin = i,
            b'E' => {
                out.push(chars[begin..=i].iter().collect());
                next = i + 1;
            }
            b'S' => {
                out.push(c.to_string());
                next = i + 1;
            }
            _ => {}
        }
    }
    if next < chars.len() {
        out.push(chars[next..].iter().collect());
    }
}

/// Splits a run the dictionary has no word for: Han runs by the model, ASCII
/// words and numbers as they are, anything else piece by piece.
fn cut_unknown(sentence: &str) -> Vec<String> {
    static HAN: OnceLock<Regex> = OnceLock::new();
    static SKIP: OnceLock<Regex> = OnceLock::new();
    let han = HAN.get_or_init(|| Regex::new(r"\p{Han}+").expect("valid pattern"));
    let skip =
        SKIP.get_or_init(|| Regex::new(r"[0-9]+\.[0-9]+|[a-zA-Z0-9]+").expect("valid pattern"));
    let mut out = Vec::new();
    let mut s = sentence;
    loop {
        let han_loc = han.find(s).map(|m| (m.start(), m.end()));
        match han_loc {
            None if s.is_empty() => break,
            Some((0, end)) => {
                cut_han(&s[..end], &mut out);
                s = &s[end..];
                continue;
            }
            _ => {}
        }
        let skip_loc = skip.find(s).map(|m| (m.start(), m.end()));
        match skip_loc {
            None if s.is_empty() => break,
            Some((0, end)) => {
                out.push(s[..end].to_owned());
                s = &s[end..];
                continue;
            }
            _ => {}
        }
        let loc = match (han_loc, skip_loc) {
            (None, None) => {
                if !s.is_empty() {
                    out.push(s.to_owned());
                }
                break;
            }
            (None, Some(loc)) | (Some(loc), None) => loc,
            (Some(h), Some(k)) => {
                if h.0 < k.0 {
                    h
                } else {
                    k
                }
            }
        };
        out.push(s[..loc.0].to_owned());
        s = &s[loc.0..];
    }
    out
}

/// What the buffered single characters become.
fn flush_buffer(buffer: &mut Vec<char>, dict: &Dictionary, out: &mut Vec<String>) {
    if buffer.is_empty() {
        return;
    }
    let text: String = buffer.iter().collect();
    if buffer.len() == 1 {
        out.push(text);
    } else if dict.freq.get(&text).is_none_or(|v| *v == 0.0) {
        out.extend(cut_unknown(&text));
    } else {
        out.extend(buffer.iter().map(|c| c.to_string()));
    }
    buffer.clear();
}

/// Cuts a run of Han letters and ASCII letters and digits by the dictionary.
fn cut_dag(sentence: &str) -> Vec<String> {
    let dict = dictionary();
    let runes: Vec<char> = sentence.chars().collect();
    let n = runes.len();
    // All words starting at each position.
    let mut dag: Vec<Vec<usize>> = Vec::with_capacity(n);
    for k in 0..n {
        let mut ends = Vec::new();
        let mut i = k;
        loop {
            let frag: String = runes[k..=i].iter().collect();
            let Some(&freq) = dict.freq.get(&frag) else {
                break;
            };
            if freq > 0.0 {
                ends.push(i);
            }
            i += 1;
            if i >= n {
                break;
            }
        }
        if ends.is_empty() {
            ends.push(k);
        }
        dag.push(ends);
    }
    // Best route from each position to the end: (log probability, last index).
    let mut routes: Vec<(f64, usize)> = vec![(0.0, 0); n + 1];
    for idx in (0..n).rev() {
        let mut best: Option<(f64, usize)> = None;
        for &i in &dag[idx] {
            let frag: String = runes[idx..=i].iter().collect();
            let own = match dict.freq.get(&frag) {
                Some(freq) => freq.ln(),
                None => 1.0f64.ln(),
            };
            let candidate = (own - dict.log_total + routes[i + 1].0, i);
            best = Some(match best {
                None => candidate,
                Some(v) => {
                    if v.0 < candidate.0 || (v.0 == candidate.0 && v.1 < candidate.1) {
                        candidate
                    } else {
                        v
                    }
                }
            });
        }
        routes[idx] = best.expect("every position has a candidate");
    }
    let mut out = Vec::new();
    let mut buffer: Vec<char> = Vec::new();
    let mut x = 0;
    while x < n {
        let y = routes[x].1 + 1;
        if y - x == 1 {
            buffer.push(runes[x]);
        } else {
            flush_buffer(&mut buffer, dict, &mut out);
            out.push(runes[x..y].iter().collect());
        }
        x = y;
    }
    flush_buffer(&mut buffer, dict, &mut out);
    out
}

/// Splits text into words; white space and other characters outside runs of
/// Han and ASCII letters come out as single pieces.
pub fn cut(text: &str) -> Vec<String> {
    static HAN: OnceLock<Regex> = OnceLock::new();
    static SKIP: OnceLock<Regex> = OnceLock::new();
    let han = HAN.get_or_init(|| Regex::new(r"[\p{Han}+A-Za-z0-9#&._]+").expect("valid pattern"));
    let skip = SKIP.get_or_init(|| Regex::new(r"\r\n|[\t\n\x0c\r ]").expect("valid pattern"));
    // Pieces between matches and the matches themselves, in order.
    fn pieces<'a>(re: &Regex, text: &'a str) -> Vec<(&'a str, bool)> {
        let mut out = Vec::new();
        let mut last = 0;
        for m in re.find_iter(text) {
            if m.start() > last {
                out.push((&text[last..m.start()], false));
            }
            out.push((m.as_str(), true));
            last = m.end();
        }
        if last < text.len() {
            out.push((&text[last..], false));
        }
        out
    }
    let mut words = Vec::new();
    for (block, is_run) in pieces(han, text) {
        if is_run {
            words.extend(cut_dag(block));
            continue;
        }
        for (piece, is_space) in pieces(skip, block) {
            if is_space {
                words.push(piece.to_owned());
            } else {
                words.extend(piece.chars().map(String::from));
            }
        }
    }
    words
}
