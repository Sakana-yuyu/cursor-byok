//! Go's `path/filepath` rules for the host platform: lexical cleaning,
//! joining and relative paths, wildcard matching and globbing. The workspace
//! checks that keep a delegated worker inside its folder are written against
//! these, so they follow Go's behaviour rather than `std::path`'s.

const SEPARATOR: u8 = if cfg!(windows) { b'\\' } else { b'/' };

fn is_sep(byte: u8) -> bool {
    if cfg!(windows) {
        byte == b'\\' || byte == b'/'
    } else {
        byte == b'/'
    }
}

fn has_prefix_fold(path: &str, prefix: &str) -> bool {
    path.len() >= prefix.len()
        && path.is_char_boundary(prefix.len())
        && path[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// The length of the `\\host\share` part of a UNC path whose host starts
/// at `prefix`.
fn unc_len(path: &str, prefix: usize) -> usize {
    let bytes = path.as_bytes();
    let mut count = 0;
    for (i, byte) in bytes.iter().enumerate().skip(prefix) {
        if is_sep(*byte) {
            count += 1;
            if count == 2 {
                return i;
            }
        }
    }
    path.len()
}

/// Length of a Windows volume prefix (`C:`, `\\host\share`, `\\?\C:`);
/// 0 elsewhere.
pub fn volume_len(path: &str) -> usize {
    if !cfg!(windows) {
        return 0;
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return 2;
    }
    if bytes.is_empty() || !is_sep(bytes[0]) {
        return 0;
    }
    if has_prefix_fold(path, "\\\\.\\UNC") {
        return unc_len(path, "\\\\.\\UNC\\".len());
    }
    if has_prefix_fold(path, "\\\\.")
        || has_prefix_fold(path, "\\\\?")
        || has_prefix_fold(path, "\\??")
    {
        if bytes.len() == 3 {
            return 3;
        }
        let rest = &bytes[4.min(bytes.len())..];
        return match rest.iter().position(|b| is_sep(*b)) {
            Some(at) => 4 + at,
            None => bytes.len(),
        };
    }
    if bytes.len() >= 2 && is_sep(bytes[1]) {
        return unc_len(path, 2);
    }
    0
}

fn to_native(text: &str) -> String {
    if cfg!(windows) {
        text.replace('/', "\\")
    } else {
        text.to_string()
    }
}

/// `filepath.VolumeName`: the volume prefix, with backslashes on Windows.
pub fn volume_name(path: &str) -> String {
    to_native(&path[..volume_len(path)])
}

/// `filepath.Clean`: the shortest equivalent path, by lexical processing.
pub fn clean(original: &str) -> String {
    let volume = volume_len(original);
    let path = &original[volume..];
    if path.is_empty() {
        let bytes = original.as_bytes();
        if volume > 1 && is_sep(bytes[0]) && is_sep(bytes[1]) {
            return to_native(original);
        }
        return format!("{original}.");
    }
    let bytes = path.as_bytes();
    let rooted = is_sep(bytes[0]);
    let n = bytes.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let (mut r, mut dotdot) = (0, 0);
    if rooted {
        out.push(SEPARATOR);
        r = 1;
        dotdot = 1;
    }
    while r < n {
        if is_sep(bytes[r]) || (bytes[r] == b'.' && (r + 1 == n || is_sep(bytes[r + 1]))) {
            r += 1;
        } else if bytes[r] == b'.'
            && r + 1 < n
            && bytes[r + 1] == b'.'
            && (r + 2 == n || is_sep(bytes[r + 2]))
        {
            r += 2;
            if out.len() > dotdot {
                // Back up over the last element and the separator before it.
                let mut w = out.len() - 1;
                while w > dotdot && !is_sep(out[w]) {
                    w -= 1;
                }
                out.truncate(w);
            } else if !rooted {
                if !out.is_empty() {
                    out.push(SEPARATOR);
                }
                out.extend_from_slice(b"..");
                dotdot = out.len();
            }
        } else {
            if (rooted && out.len() != 1) || (!rooted && !out.is_empty()) {
                out.push(SEPARATOR);
            }
            while r < n && !is_sep(bytes[r]) {
                out.push(bytes[r]);
                r += 1;
            }
        }
    }
    if out.is_empty() {
        out.push(b'.');
    }
    let body = String::from_utf8_lossy(&out).into_owned();
    to_native(&format!("{}{}", &original[..volume], body))
}

/// `filepath.Join`: the non-empty parts joined and cleaned.
pub fn join(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    if cfg!(windows) {
        let mut joined = String::new();
        let mut last = 0u8;
        for part in parts {
            let mut part = part;
            if joined.is_empty() {
                // The first part goes in as it is.
            } else if last == b'\\' || last == b'/' {
                part = part.trim_start_matches(['\\', '/']);
            } else if last == b':' {
                // "C:" and "f" make "C:f"; a leading slash is kept.
            } else {
                joined.push('\\');
            }
            if !part.is_empty() {
                joined.push_str(part);
                last = *part.as_bytes().last().unwrap();
            }
        }
        if joined.is_empty() {
            return String::new();
        }
        return clean(&joined);
    }
    clean(&parts.join(&(SEPARATOR as char).to_string()))
}

pub fn is_abs(path: &str) -> bool {
    if cfg!(windows) {
        let volume = volume_len(path);
        if volume == 0 {
            return false;
        }
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1]) {
            return true;
        }
        let rest = &bytes[volume..];
        return !rest.is_empty() && is_sep(rest[0]);
    }
    path.starts_with('/')
}

fn same_word(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// `filepath.Rel`: how to get from `base` to `target`, or an error saying
/// it cannot be done.
pub fn rel(base_path: &str, target_path: &str) -> Result<String, String> {
    let base_vol = volume_name(base_path);
    let target_vol = volume_name(target_path);
    let base_clean = clean(base_path);
    let target_clean = clean(target_path);
    if same_word(&target_clean, &base_clean) {
        return Ok(".".to_string());
    }
    let mut base = base_clean[volume_len(&base_clean)..].to_string();
    let mut target = target_clean[volume_len(&target_clean)..].to_string();
    if base == "." {
        base.clear();
    } else if base.is_empty() && volume_len(&base_vol) > 2 {
        base = (SEPARATOR as char).to_string();
    }
    if target == "." {
        target.clear();
    }
    let base_slashed = base.as_bytes().first() == Some(&SEPARATOR);
    let target_slashed = target.as_bytes().first() == Some(&SEPARATOR);
    let fail = || format!("Rel: can't make {target_path} relative to {base_path}");
    if base_slashed != target_slashed || !same_word(&base_vol, &target_vol) {
        return Err(fail());
    }
    let (b, t) = (base.as_bytes(), target.as_bytes());
    let (bl, tl) = (b.len(), t.len());
    let (mut b0, mut bi, mut t0, mut ti) = (0, 0, 0, 0);
    loop {
        while bi < bl && b[bi] != SEPARATOR {
            bi += 1;
        }
        while ti < tl && t[ti] != SEPARATOR {
            ti += 1;
        }
        if !same_word(&target[t0..ti], &base[b0..bi]) {
            break;
        }
        if bi < bl {
            bi += 1;
        }
        if ti < tl {
            ti += 1;
        }
        b0 = bi;
        t0 = ti;
    }
    if &base[b0..bi] == ".." {
        return Err(fail());
    }
    if b0 != bl {
        let seps = base[b0..bl].bytes().filter(|c| *c == SEPARATOR).count();
        let mut out = String::from("..");
        for _ in 0..seps {
            out.push(SEPARATOR as char);
            out.push_str("..");
        }
        if t0 != tl {
            out.push(SEPARATOR as char);
            out.push_str(&target[t0..]);
        }
        return Ok(out);
    }
    Ok(target[t0..].to_string())
}

/// The path with symbolic links resolved, when it exists. The `\\?\` prefix
/// Windows adds is taken off again.
pub fn eval_symlinks(path: &str) -> Option<String> {
    let resolved = std::fs::canonicalize(path).ok()?;
    let text = resolved.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        return Some(format!("\\\\{rest}"));
    }
    Some(text.strip_prefix("\\\\?\\").unwrap_or(&text).to_string())
}

/// `filepath.Abs` for a path that may be relative to the working folder.
pub fn abs(path: &str) -> Option<String> {
    if is_abs(path) {
        return Some(clean(path));
    }
    let cwd = std::env::current_dir().ok()?.to_string_lossy().into_owned();
    // A path with a root but no drive belongs to the working folder's drive.
    if cfg!(windows) && volume_len(path) == 0 && path.starts_with(['/', '\\']) {
        return Some(clean(&format!("{}{path}", volume_name(&cwd))));
    }
    Some(join(&[&cwd, path]))
}

#[derive(Debug, PartialEq, Eq)]
pub struct BadPattern;

fn utf8_len_first(text: &[u8]) -> (Option<char>, usize) {
    match std::str::from_utf8(&text[..text.len().min(4)]) {
        Ok(valid) => (
            valid.chars().next(),
            valid.chars().next().map_or(0, char::len_utf8),
        ),
        Err(error) => {
            let good = error.valid_up_to();
            if good > 0 {
                let valid = std::str::from_utf8(&text[..good]).unwrap_or("");
                (
                    valid.chars().next(),
                    valid.chars().next().map_or(0, char::len_utf8),
                )
            } else {
                (None, 1)
            }
        }
    }
}

fn scan_chunk(pattern: &[u8]) -> (bool, &[u8], &[u8]) {
    let mut start = 0;
    let mut star = false;
    while start < pattern.len() && pattern[start] == b'*' {
        start += 1;
        star = true;
    }
    let pattern = &pattern[start..];
    let mut in_range = false;
    let mut i = 0;
    while i < pattern.len() {
        match pattern[i] {
            b'\\' if !cfg!(windows) => {
                if i + 1 < pattern.len() {
                    i += 1;
                }
            }
            b'[' => in_range = true,
            b']' => in_range = false,
            b'*' if !in_range => break,
            _ => {}
        }
        i += 1;
    }
    (star, &pattern[..i], &pattern[i..])
}

fn get_esc(chunk: &[u8]) -> Result<(char, &[u8]), BadPattern> {
    if chunk.is_empty() || chunk[0] == b'-' || chunk[0] == b']' {
        return Err(BadPattern);
    }
    let mut chunk = chunk;
    if chunk[0] == b'\\' && !cfg!(windows) {
        chunk = &chunk[1..];
        if chunk.is_empty() {
            return Err(BadPattern);
        }
    }
    let (rune, n) = utf8_len_first(chunk);
    let Some(rune) = rune else {
        return Err(BadPattern);
    };
    let rest = &chunk[n..];
    if rest.is_empty() {
        return Err(BadPattern);
    }
    Ok((rune, rest))
}

fn match_chunk<'a>(mut chunk: &[u8], mut s: &'a [u8]) -> Result<Option<&'a [u8]>, BadPattern> {
    let mut failed = false;
    while !chunk.is_empty() {
        if !failed && s.is_empty() {
            failed = true;
        }
        match chunk[0] {
            b'[' => {
                let mut r = '\u{fffd}';
                if !failed {
                    let (rune, n) = utf8_len_first(s);
                    r = rune.unwrap_or('\u{fffd}');
                    s = &s[n..];
                }
                chunk = &chunk[1..];
                let mut negated = false;
                if !chunk.is_empty() && chunk[0] == b'^' {
                    negated = true;
                    chunk = &chunk[1..];
                }
                let mut matched = false;
                let mut ranges = 0;
                loop {
                    if !chunk.is_empty() && chunk[0] == b']' && ranges > 0 {
                        chunk = &chunk[1..];
                        break;
                    }
                    let (lo, rest) = get_esc(chunk)?;
                    chunk = rest;
                    let mut hi = lo;
                    if chunk[0] == b'-' {
                        let (high, rest) = get_esc(&chunk[1..])?;
                        hi = high;
                        chunk = rest;
                    }
                    if lo <= r && r <= hi {
                        matched = true;
                    }
                    ranges += 1;
                }
                if matched == negated {
                    failed = true;
                }
            }
            b'?' => {
                if !failed {
                    if s[0] == SEPARATOR {
                        failed = true;
                    }
                    let (_, n) = utf8_len_first(s);
                    s = &s[n..];
                }
                chunk = &chunk[1..];
            }
            other => {
                if other == b'\\' && !cfg!(windows) {
                    chunk = &chunk[1..];
                    if chunk.is_empty() {
                        return Err(BadPattern);
                    }
                }
                if !failed {
                    if chunk[0] != s[0] {
                        failed = true;
                    }
                    s = &s[1..];
                }
                chunk = &chunk[1..];
            }
        }
    }
    Ok(if failed { None } else { Some(s) })
}

/// `filepath.Match`: whether `name` fits the wildcard `pattern`.
pub fn matches(pattern: &str, name: &str) -> Result<bool, BadPattern> {
    let mut pattern = pattern.as_bytes();
    let mut name = name.as_bytes();
    'pattern: while !pattern.is_empty() {
        let (star, chunk, rest) = scan_chunk(pattern);
        pattern = rest;
        if star && chunk.is_empty() {
            return Ok(!name.contains(&SEPARATOR));
        }
        let first = match_chunk(chunk, name);
        if let Ok(Some(tail)) = first
            && (tail.is_empty() || !pattern.is_empty())
        {
            name = tail;
            continue;
        }
        first?;
        if star {
            let mut i = 0;
            while i < name.len() && name[i] != SEPARATOR {
                match match_chunk(chunk, &name[i + 1..]) {
                    Ok(Some(tail)) => {
                        if pattern.is_empty() && !tail.is_empty() {
                            i += 1;
                            continue;
                        }
                        name = tail;
                        continue 'pattern;
                    }
                    Err(error) => return Err(error),
                    Ok(None) => {}
                }
                i += 1;
            }
        }
        return Ok(false);
    }
    Ok(name.is_empty())
}

fn has_meta(path: &str) -> bool {
    if cfg!(windows) {
        path.contains(['*', '?', '['])
    } else {
        path.contains(['*', '?', '[', '\\'])
    }
}

fn split(path: &str) -> (&str, &str) {
    let volume = volume_len(path);
    let bytes = path.as_bytes();
    let mut i = bytes.len();
    while i > volume && !is_sep(bytes[i - 1]) {
        i -= 1;
    }
    (&path[..i], &path[i..])
}

fn clean_glob_dir(dir: &str) -> (usize, String) {
    if !cfg!(windows) {
        return match dir {
            "" => (0, ".".to_string()),
            "/" => (0, dir.to_string()),
            _ => (0, dir[..dir.len() - 1].to_string()),
        };
    }
    let volume = volume_len(dir);
    let bytes = dir.as_bytes();
    if dir.is_empty() {
        (0, ".".to_string())
    } else if volume + 1 == dir.len() && is_sep(bytes[bytes.len() - 1]) {
        (volume + 1, dir.to_string())
    } else if volume == dir.len() && dir.len() == 2 {
        (volume, format!("{dir}."))
    } else {
        let volume = volume.min(dir.len() - 1);
        (volume, dir[..dir.len() - 1].to_string())
    }
}

fn glob_dir(dir: &str, pattern: &str, matches_out: &mut Vec<String>) -> Result<(), BadPattern> {
    let Ok(meta) = std::fs::metadata(dir) else {
        return Ok(());
    };
    if !meta.is_dir() {
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        if matches(pattern, &name)? {
            matches_out.push(join(&[dir, &name]));
        }
    }
    Ok(())
}

/// `filepath.Glob`: the paths that fit the pattern, each directory's entries
/// in name order. Errors reading a directory are ignored.
pub fn glob(pattern: &str) -> Result<Vec<String>, BadPattern> {
    matches(pattern, "")?;
    if !has_meta(pattern) {
        return Ok(if std::fs::symlink_metadata(pattern).is_ok() {
            vec![pattern.to_string()]
        } else {
            Vec::new()
        });
    }
    let (dir, file) = split(pattern);
    let (volume, dir) = clean_glob_dir(dir);
    if !has_meta(&dir[volume..]) {
        let mut out = Vec::new();
        glob_dir(&dir, file, &mut out)?;
        return Ok(out);
    }
    if dir == pattern {
        return Err(BadPattern);
    }
    let mut out = Vec::new();
    for parent in glob(&dir)? {
        glob_dir(&parent, file, &mut out)?;
    }
    Ok(out)
}

/// `filepath.Base`: the last element of the path.
pub fn base(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let mut path = path.as_bytes();
    while let Some((&last, rest)) = path.split_last() {
        if !is_sep(last) {
            break;
        }
        path = rest;
    }
    let text = std::str::from_utf8(path).unwrap_or_default();
    let bytes = &text.as_bytes()[volume_len(text)..];
    let start = bytes
        .iter()
        .rposition(|byte| is_sep(*byte))
        .map_or(0, |index| index + 1);
    let last = &bytes[start..];
    if last.is_empty() {
        return (SEPARATOR as char).to_string();
    }
    String::from_utf8_lossy(last).into_owned()
}

/// `filepath.Dir`: everything but the last element.
pub fn dir(path: &str) -> String {
    let vol = volume_len(path);
    let bytes = path.as_bytes();
    let mut end = bytes.len();
    while end > vol && !is_sep(bytes[end - 1]) {
        end -= 1;
    }
    let cleaned = clean(&path[vol..end]);
    if cleaned == "." && vol > 2 {
        return path[..vol].to_string();
    }
    format!("{}{}", &path[..vol], cleaned)
}

/// `filepath.Ext`: the suffix beginning at the final dot in the final
/// element, empty when there is no dot.
pub fn ext(path: &str) -> String {
    // Go scans the raw path backwards: a trailing separator means no
    // extension at all, even when an element further up has a dot.
    let bytes = path.as_bytes();
    let mut index = bytes.len();
    while index > 0 && !is_sep(bytes[index - 1]) {
        index -= 1;
        if bytes[index] == b'.' {
            return path[index..].to_string();
        }
    }
    String::new()
}
