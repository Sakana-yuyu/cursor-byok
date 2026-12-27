//! The read-only query tools, against what Go's `executeLocalQueryTool` did
//! on the same folder.
#![cfg(windows)]

use cursor_backend::go_path::eval_symlinks;
use cursor_backend::local_query::execute;
use serde_json::Value;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn build(root: &std::path::Path) {
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (
            "a.txt".into(),
            b"alpha one\nBeta two\r\nalpha three\n".to_vec(),
        ),
        ("b.go".into(), b"package b\nfunc Alpha() {}\n".to_vec()),
        (
            "sub/c.go".into(),
            b"package c\n// alpha\nfunc C() {}\n".to_vec(),
        ),
        (
            "sub/deep/d.go".into(),
            b"package d\nvar alpha = 1\n".to_vec(),
        ),
        ("sub/deep/e.txt".into(), b"nothing here\n".to_vec()),
        ("Mixed.TXT".into(), b"MIXED alpha\n".to_vec()),
        ("x[y].txt".into(), b"bracket alpha\n".to_vec()),
        ("dir with space/f.txt".into(), b"space alpha\n".to_vec()),
        (
            "node_modules/n.js".into(),
            b"alpha in node_modules\n".to_vec(),
        ),
        (".git/config".into(), b"alpha in git\n".to_vec()),
        (
            "bin.dat".into(),
            b"bad \xff\xfe bytes alpha\nsecond \xc3 line\n".to_vec(),
        ),
        (
            "unicode.txt".into(),
            "héllo wörld alpha\nÜber\n".as_bytes().to_vec(),
        ),
        (
            "big.txt".into(),
            "0123456789abcdef\n".repeat(6000).into_bytes(),
        ),
        ("huge.txt".into(), "x".repeat(600 * 1024).into_bytes()),
        (
            "many/m.txt".into(),
            format!("alpha long line {}\n", "y".repeat(200))
                .repeat(400)
                .into_bytes(),
        ),
        ("trail.txt".into(), b"alpha\n\n\n".to_vec()),
        ("subd.go".into(), b"alpha subd\n".to_vec()),
        ("a/txt".into(), b"alpha a-txt\n".to_vec()),
        ("d$e.txt".into(), b"alpha dollar\n".to_vec()),
        (
            "uni.txt".into(),
            "é\n٣\n\u{a0}\naé\na\n_\n".as_bytes().to_vec(),
        ),
        ("read64.txt".into(), "r".repeat(65536).into_bytes()),
        ("read64p.txt".into(), "r".repeat(65537).into_bytes()),
        (
            "edge/e1.txt".into(),
            format!("alpha\n{}", "x".repeat(524288 - 6)).into_bytes(),
        ),
        (
            "edge/e2.txt".into(),
            format!("alpha\n{}", "x".repeat(524289 - 6)).into_bytes(),
        ),
        ("t32a/f.txt".into(), "z".repeat(32760).into_bytes()),
        ("t32b/f.txt".into(), "z".repeat(32761).into_bytes()),
        (
            "w.txt".into(),
            "word wörd w_rd 12 ٣\tz\n".as_bytes().to_vec(),
        ),
    ];
    for i in 0..230 {
        files.push((
            format!("many/f{i:03}.txt"),
            format!("alpha {i}\n").into_bytes(),
        ));
    }
    for (name, body) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    std::fs::create_dir_all(root.join("empty")).unwrap();
}

#[test]
fn query_tools_match_go() {
    let parent_raw = std::env::temp_dir().join(format!("local-query-test-{}", std::process::id()));
    // A earlier run that died may have left its directory under the same pid.
    let _ = std::fs::remove_dir_all(&parent_raw);
    std::fs::create_dir_all(&parent_raw).unwrap();
    let parent = eval_symlinks(&parent_raw.to_string_lossy()).unwrap();
    let root = format!("{parent}\\ws");
    build(std::path::Path::new(&root));
    std::fs::write(format!("{parent}\\outside.txt"), "secret alpha\n").unwrap();
    std::fs::create_dir_all(format!("{parent}\\outdir")).unwrap();
    std::fs::write(format!("{parent}\\outdir\\x.txt"), "outside alpha\n").unwrap();
    let made = std::process::Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &format!("{root}\\link"),
            &format!("{parent}\\outdir"),
        ])
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}{}",
        String::from_utf8_lossy(&made.stdout),
        String::from_utf8_lossy(&made.stderr)
    );
    for count in [20000, 20001] {
        let dir = format!("{parent}\\lots{count}");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..count {
            std::fs::write(format!("{dir}\\{i}.t"), "").unwrap();
        }
    }
    let fix = |s: &str| s.replace(&root, "<ROOT>").replace(&parent, "<PARENT>");
    let unfix = |s: &str| s.replace("<ROOT>", &root).replace("<PARENT>", &parent);
    let mut rows = 0;
    for line in include_str!("golden/local_query.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let result = execute(
            text(&row["tool"]),
            &unfix(text(&row["args"])),
            &unfix(text(&row["ws"])),
            &|| None,
        );
        let (out, err) = match result {
            Ok(out) => (out, String::new()),
            Err(message) => (String::new(), message),
        };
        // Go's EvalSymlinks does not follow an NTFS junction, so Go lets a
        // worker through one that leads out of the workspace. This port
        // follows it and turns the path down.
        let args = text(&row["args"]);
        let tool = text(&row["tool"]);
        let through_link = (args.contains("\"path\":\"link") || args.contains(".\\\\link"))
            || (tool == "Read" && args.contains("link\\\\x.txt"))
            || (tool == "Glob" && args.contains("link\\\\*"));
        if !text(&row["err"]).starts_with("decode ")
            && matches!(tool, "Read" | "Ls" | "Grep" | "Glob")
            && through_link
        {
            assert!(
                err.starts_with("path escapes workspace: "),
                "{} {args}: {err}",
                row["tool"]
            );
            continue;
        }
        let expected = if text(&row["tool"]) == "Glob" {
            text(&row["out"])
                .split('\n')
                .filter(|path| !path.contains("<ROOT>\\link"))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            text(&row["out"]).to_string()
        };
        let expected = if expected.is_empty() && !text(&row["out"]).is_empty() {
            "（无匹配）".to_string()
        } else {
            expected
        };
        assert_eq!(fix(&out), expected, "{} {}", row["tool"], row["args"]);
        if text(&row["err"]).starts_with("invalid grep pattern: ") {
            // The regex crate words its syntax errors its own way.
            assert!(
                err.starts_with("invalid grep pattern: "),
                "{} {}",
                row["tool"],
                row["args"]
            );
        } else if text(&row["err"]).contains("invalid character") {
            // The detail of a syntax error is each parser's own.
            assert!(
                err.starts_with("decode "),
                "{} {}",
                row["tool"],
                row["args"]
            );
        } else {
            assert_eq!(
                fix(&err),
                text(&row["err"]),
                "{} {}",
                row["tool"],
                row["args"]
            );
        }
    }
    assert!(rows > 200);
    std::fs::remove_dir_all(&parent_raw).ok();
}
