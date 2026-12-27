//! Replays recorded image-reading scenarios and compares them with Go.

use std::net::IpAddr;

use cursor_backend::history::Timestamp;
use cursor_backend::model::types::{ImageContent, Message};
use cursor_backend::vision_archive::*;
use serde_json::{Value, json};

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(s).collect()
}

fn messages(value: &Value) -> Vec<Message> {
    serde_json::from_value(value.clone()).unwrap_or_default()
}

fn project(messages: &[Message]) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|m| {
                let parts: Vec<Value> = m
                    .content_parts
                    .iter()
                    .map(|p| {
                        let mut v = json!({"type": p.part_type, "text": p.text, "has_image": p.image.is_some()});
                        if let Some(image) = &p.image {
                            v["path"] = json!(image.path);
                            v["data"] = json!(String::from_utf8_lossy(&image.data));
                        }
                        v
                    })
                    .collect();
                json!({"role": m.role, "content": m.content, "parts": if parts.is_empty() { Value::Null } else { Value::Array(parts) }})
            })
            .collect(),
    )
}

/// Go writes no parts as `null`.
fn tidy(value: &Value) -> Value {
    match value {
        Value::Array(items) if items.is_empty() => Value::Null,
        Value::Array(items) => Value::Array(items.iter().map(tidy).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), tidy(v))).collect())
        }
        other => other.clone(),
    }
}

fn masked_file(text: &str) -> Value {
    let Ok(mut value) = serde_json::from_str::<Value>(text) else {
        return json!(text);
    };
    if let Some(entries) = value["entries"].as_object_mut() {
        for entry in entries.values_mut() {
            if entry["at"] != "2023-05-06T07:08:09Z" {
                entry["at"] = json!("NOW");
            }
        }
    }
    value
}

#[test]
fn scenarios_match_go() {
    for (n, line) in include_str!("golden/vision_archive.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("row {n}");
        match row["kind"].as_str().unwrap() {
            "prompt" => assert_eq!(
                build_prompt(&s(&row["mode"]), &s(&row["q"]), &s(&row["ctx"])),
                s(&row["out"]),
                "{at}"
            ),
            "ip" => {
                let text = s(&row["in"]);
                let parsed = text.parse::<IpAddr>();
                assert_eq!(
                    parsed.is_ok(),
                    row["parsed"].as_bool().unwrap(),
                    "{at} {text:?}"
                );
                if let Ok(ip) = parsed {
                    assert_eq!(
                        is_private_or_reserved_ip(ip),
                        row["reserved"].as_bool().unwrap(),
                        "{at} {text:?}"
                    );
                }
            }
            "url" => {
                let got = validate_image_url(&s(&row["raw"]));
                assert_eq!(
                    got.is_err(),
                    row["err"].as_bool().unwrap(),
                    "{at} {}",
                    s(&row["raw"])
                );
                // Go's text for a parse error names its own parser.
                if let (Err(message), Some(want)) = (&got, row["msg"].as_str())
                    && !want.contains("invalid url")
                {
                    assert_eq!(message, want, "{at}");
                }
            }
            "keys" => {
                let go_root = "ROOT";
                let mut file_path = None;
                let image = row.get("image").filter(|v| !v.is_null()).map(|image| {
                    let mut path = s(&image["path"]);
                    if path.starts_with(go_root)
                        && let Some(content) = image["file"].as_str()
                    {
                        let p = std::env::temp_dir()
                            .join(format!("vision-rs-{}-{n}.png", std::process::id()));
                        std::fs::write(&p, content).unwrap();
                        path = p.to_string_lossy().into_owned();
                        file_path = Some(p);
                    }
                    ImageContent {
                        mime_type: String::new(),
                        path,
                        data: s(&image["data"]).into_bytes(),
                    }
                });
                assert_eq!(
                    archive_keys(&s(&row["conv"]), image.as_ref()),
                    strings(&row["archive_keys"]),
                    "{at}"
                );
                assert_eq!(
                    cache_key(&s(&row["req"]), image.as_ref()),
                    s(&row["cache_key"]),
                    "{at}"
                );
                let built = build_image_content(image.as_ref());
                let want = &row["build"];
                match built {
                    Err(message) => {
                        assert!(want["err"].as_bool().unwrap(), "{at}");
                        assert_eq!(message, s(&want["msg"]), "{at}");
                    }
                    Ok(source) => {
                        // Go downloads a URL; here that is a request to do so.
                        let (data, path) = match source {
                            ImageSource::Ready(i) => (i.data, i.path),
                            ImageSource::Fetch(url) => (Vec::new(), url),
                        };
                        if !want["err"].as_bool().unwrap() && !s(&want["data"]).is_empty() {
                            assert_eq!(String::from_utf8_lossy(&data), s(&want["data"]), "{at}");
                        }
                        if !s(&want["path"]).is_empty()
                            && !path.starts_with("http")
                            && !path.starts_with(std::env::temp_dir().to_str().unwrap())
                        {
                            assert_eq!(path, s(&want["path"]), "{at}");
                        }
                    }
                }
                if let Some(p) = file_path {
                    let _ = std::fs::remove_file(p);
                }
            }
            "filter" => {
                let tools = strings(&row["tools"]);
                assert_eq!(
                    filter_tool_descriptor_by_name(&tools, &s(&row["name"])),
                    strings(&row["out"]),
                    "{at}"
                );
            }
            "name" => {
                let names: std::collections::HashMap<String, String> = row["names"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), s(v)))
                    .collect();
                assert_eq!(
                    resolve_model_name(&names, &s(&row["id"])),
                    s(&row["out"]),
                    "{at}"
                );
            }
            "count" => {
                let msgs = messages(&row["msgs"]);
                assert_eq!(
                    count_resolvable_image_parts(&msgs) as u64,
                    row["n"].as_u64().unwrap(),
                    "{at}"
                );
                assert_eq!(
                    messages_contain_image(&msgs),
                    row["has"].as_bool().unwrap(),
                    "{at}"
                );
            }
            "cache" => {
                let mut cache = ReadingCache::new(row["limit"].as_u64().unwrap() as usize);
                for (i, op) in row["ops"].as_array().unwrap().iter().enumerate() {
                    let key = s(&op["key"]);
                    let here = format!("{at} op {i}");
                    if op["op"] == "put" {
                        let error = op["err"].as_bool().unwrap().then(|| "e".to_string());
                        cache.put(&key, s(&op["text"]), error);
                    } else {
                        let got = cache.get(&key);
                        assert_eq!(got.is_some(), op["hit"].as_bool().unwrap(), "{here}");
                        if let Some((text, _)) = got {
                            assert_eq!(text, s(&op["text"]), "{here}");
                        }
                    }
                    assert_eq!(cache.order(), strings(&op["order"]), "{here}");
                    assert_eq!(cache.len() as u64, op["len"].as_u64().unwrap(), "{here}");
                }
            }
            "archive" => {
                let root =
                    std::env::temp_dir().join(format!("vision-arch-rs-{}-{n}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                let conv = s(&row["conv"]);
                if !row["seed"].is_null() {
                    let path = root.join(conv.trim()).join(ARCHIVE_FILE_NAME);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    match row["seed"].as_str() {
                        Some(text) => std::fs::write(path, text).unwrap(),
                        None => std::fs::write(path, row["seed"].to_string()).unwrap(),
                    }
                }
                let mut archive =
                    VisionArchive::new(&root, row["limit"].as_u64().unwrap() as usize);
                for (i, op) in row["ops"].as_array().unwrap().iter().enumerate() {
                    let here = format!("{at} op {i} {}", op["op"]);
                    let conv = s(&op["conv"]);
                    let msgs = messages(&op["msgs"]);
                    match op["op"].as_str().unwrap() {
                        "store" => archive.store(
                            &conv,
                            &strings(&op["keys"]),
                            &s(&op["text"]),
                            Timestamp::now(),
                        ),
                        "all" => assert_eq!(
                            archive.all_archived(&conv, &msgs),
                            op["out"].as_bool().unwrap(),
                            "{here}"
                        ),
                        _ => assert_eq!(
                            tidy(&project(&archive.replace_from_archive(&conv, &msgs))),
                            tidy(&op["out"]),
                            "{here}"
                        ),
                    }
                    assert_eq!(
                        archive.len() as u64,
                        op["archive_len"].as_u64().unwrap(),
                        "{here}"
                    );
                }
                let mut files = serde_json::Map::new();
                let mut stack = vec![root.clone()];
                while let Some(dir) = stack.pop() {
                    for entry in std::fs::read_dir(&dir).unwrap() {
                        let path = entry.unwrap().path();
                        if path.is_dir() {
                            stack.push(path);
                        } else {
                            let rel = path
                                .strip_prefix(&root)
                                .unwrap()
                                .to_string_lossy()
                                .replace('\\', "/");
                            files
                                .insert(rel, masked_file(&std::fs::read_to_string(&path).unwrap()));
                        }
                    }
                }
                let want: serde_json::Map<String, Value> = row["files"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), masked_file(v.as_str().unwrap())))
                    .collect();
                assert_eq!(Value::Object(files), Value::Object(want), "{at} files");
                let _ = std::fs::remove_dir_all(&root);
            }
            other => panic!("unknown row kind {other}"),
        }
    }
}

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vision-hand-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn bytes(data: &str) -> ImageContent {
    ImageContent {
        mime_type: String::new(),
        path: String::new(),
        data: data.as_bytes().to_vec(),
    }
}

#[test]
fn a_url_is_fetched_and_a_path_is_used_as_it_is() {
    let url = ImageContent {
        path: " https://h/x.png ".into(),
        ..Default::default()
    };
    assert_eq!(
        build_image_content(Some(&url)),
        Ok(ImageSource::Fetch("https://h/x.png".into()))
    );
    let url = ImageContent {
        path: "http://h/x.png".into(),
        ..Default::default()
    };
    assert!(matches!(
        build_image_content(Some(&url)),
        Ok(ImageSource::Fetch(_))
    ));
    let local = ImageContent {
        path: "C:/a/b.png".into(),
        ..Default::default()
    };
    assert!(matches!(
        build_image_content(Some(&local)),
        Ok(ImageSource::Ready(_))
    ));
    let both = ImageContent {
        path: "http://h/x.png".into(),
        data: b"x".to_vec(),
        ..Default::default()
    };
    assert!(matches!(
        build_image_content(Some(&both)),
        Ok(ImageSource::Ready(_))
    ));
}

#[test]
fn an_empty_file_is_keyed_by_its_path() {
    let dir = temp("empty");
    let path = dir.join("e.png");
    std::fs::write(&path, "").unwrap();
    let image = ImageContent {
        path: path.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let keys = archive_keys("c", Some(&image));
    assert!(keys[0].starts_with("c#p:"), "{keys:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_file_is_read_once_per_conversation() {
    let dir = temp("once");
    let conv_dir = dir.join("c");
    std::fs::create_dir_all(&conv_dir).unwrap();
    let file = |text: &str| {
        format!("{{\"entries\":{{\"h\":{{\"text\":\"{text}\",\"at\":\"2023-05-06T07:08:09Z\"}}}}}}")
    };
    std::fs::write(conv_dir.join(ARCHIVE_FILE_NAME), file("first")).unwrap();
    let mut archive = VisionArchive::new(&dir, 10);
    let key = vec!["c#h".to_string()];
    assert_eq!(archive.lookup("c", &key), Some("first".into()));
    std::fs::write(conv_dir.join(ARCHIVE_FILE_NAME), file("second")).unwrap();
    assert_eq!(archive.lookup("c", &key), Some("first".into()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nothing_is_written_when_no_key_belongs_to_the_conversation() {
    let dir = temp("nowrite");
    let mut archive = VisionArchive::new(&dir, 10);
    archive.store("c", &["other#x".to_string()], "text", Timestamp::now());
    assert!(!dir.join("c").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn overflow_forgets_that_files_were_read() {
    let dir = temp("overflow");
    let mut archive = VisionArchive::new(&dir, 1);
    let key_a = archive_keys("a", Some(&bytes("alpha")));
    let key_b = archive_keys("b", Some(&bytes("beta")));
    assert_eq!(archive.lookup("a", &key_a), None);
    archive.store("a", &key_a, "A", Timestamp::now());
    archive.store("b", &key_b, "B", Timestamp::now());
    // The cleared archive reads the file of `a` again.
    assert_eq!(archive.lookup("a", &key_a), Some("A".into()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn text_parts_of_blank_text_do_not_count() {
    use cursor_backend::model::types::ContentPart;
    let text = |t: &str| ContentPart {
        part_type: "text".into(),
        text: t.into(),
        image: None,
    };
    assert_eq!(collapse_text_parts(&[text(" "), text("a"), text("")]), "a");
    let key = cache_key(" r ", Some(&bytes("alpha")));
    assert_eq!(key.len(), "r#".len() + 24);
    assert!(key.starts_with("r#"));
}
