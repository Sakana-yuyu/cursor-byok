//! The Rust port of `internal/routing/`.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

// ---------- helpers ----------

fn get_str<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn get_bool(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn get_i64(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn get_list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

// ---------- Policy ----------

const STRATEGIES: [&str; 5] = ["manual", "balanced", "latency", "cost", "stability"];

/// Port of `DefaultPolicy` (`engine.go:133`).
pub fn default_policy() -> Result<Value, String> {
    // The wire schema writes every Policy field; omit none.
    Ok(json!({
        "enabled": false,
        "strategy": "manual",
        "sessionAffinity": false,
        "maxFailoverAttempts": 0,
        "dailyBudgetMicrosUsd": 0,
        "sessionBudgetMicrosUsd": 0,
        "minimumBalanceMicrosUsd": 0,
        "maximumThinkingEffort": "",
        "latencyWeight": 25,
        "costWeight": 25,
        "reliabilityWeight": 25,
        "balanceWeight": 25,
        "capabilityRules": Value::Null,
    }))
}

/// Port of `NormalizePolicy` (`engine.go:145`).
pub fn normalize_policy(input: Value) -> Result<Value, String> {
    let mut out = Map::new();
    out.insert("enabled".to_string(), json!(get_bool(&input, "enabled")));
    out.insert(
        "sessionAffinity".to_string(),
        json!(get_bool(&input, "sessionAffinity")),
    );
    let thinking = get_str(&input, "maximumThinkingEffort").trim().to_string();
    out.insert("maximumThinkingEffort".to_string(), json!(thinking));
    // Go `NormalizePolicy` always produces a non-nil slice
    // (`append([]CapabilityRule{}, input.CapabilityRules...)`), unlike
    // `DefaultPolicy` which leaves it nil — emit `[]`, never `null`.
    let rules = get_list(&input, "capabilityRules");
    out.insert(
        "capabilityRules".to_string(),
        if rules.is_empty() {
            json!(Vec::<Value>::new())
        } else {
            json!(rules)
        },
    );
    let mut strategy = get_str(&input, "strategy").trim().to_string();
    if strategy.is_empty() {
        strategy = "manual".to_string();
    }
    if !STRATEGIES.contains(&strategy.as_str()) {
        return Err("strategy is invalid".to_string());
    }
    out.insert("strategy".to_string(), json!(strategy));
    let attempts = get_i64(&input, "maxFailoverAttempts");
    if !(0..=5).contains(&attempts) {
        return Err("max failover attempts is invalid".to_string());
    }
    out.insert("maxFailoverAttempts".to_string(), json!(attempts));
    for key in [
        "dailyBudgetMicrosUsd",
        "sessionBudgetMicrosUsd",
        "minimumBalanceMicrosUsd",
    ] {
        let amount = get_i64(&input, key);
        if amount < 0 {
            return Err("budget must be >= 0".to_string());
        }
        out.insert(key.to_string(), json!(amount));
    }
    let weight_keys = [
        "latencyWeight",
        "costWeight",
        "reliabilityWeight",
        "balanceWeight",
    ];
    let mut weights: Vec<i64> = weight_keys.iter().map(|k| get_i64(&input, k)).collect();
    let mut sum = 0i64;
    for w in &weights {
        if !(0..=100).contains(w) {
            return Err("weight is invalid".to_string());
        }
        sum += w;
    }
    if sum == 0 {
        weights = vec![25i64; 4];
    }
    for (key, w) in weight_keys.iter().zip(weights) {
        out.insert(key.to_string(), json!(w));
    }
    Ok(Value::Object(out))
}

// ---------- Rank ----------

struct Score {
    channel_id: String,
    eligible: bool,
    score: i64,
    reason_codes: Vec<String>,
    recent_ttft_ms: i64,
    recent_success_bp: i64,
    estimated_cost_micros: i64,
    pricing_known: bool,
}

fn has_capability(values: &[Value], want: &str) -> bool {
    let want = want.trim();
    values.iter().any(|v| {
        v.as_str()
            .map(|s| s.trim().eq_ignore_ascii_case(want))
            .unwrap_or(false)
    })
}

fn order_of(candidates: &[Value], channel_id: &str) -> i64 {
    for c in candidates {
        if get_str(c, "channelId") == channel_id {
            return get_i64(c, "configOrder");
        }
    }
    1 << 20
}

fn latency_score(ttft: i64) -> i64 {
    if ttft <= 0 {
        return 0;
    }
    (1000 - ttft).max(0)
}

fn cost_score(candidate: &Value) -> i64 {
    if !get_bool(candidate, "pricingKnown") {
        return 0;
    }
    (1000 - get_i64(candidate, "estimatedCostMicrosUsd") / 1000).max(0)
}

fn balance_score(candidate: &Value) -> i64 {
    let remaining_bp = get_i64(candidate, "usageRemainingBasisPoints");
    if remaining_bp > 0 {
        return (remaining_bp / 100).min(100);
    }
    if get_bool(candidate, "balanceKnown") {
        return (get_i64(candidate, "balanceMicrosUsd") / 1_000_000).min(100);
    }
    0
}

fn score_candidate(policy: &Value, request: &Value, candidate: &Value) -> Score {
    let mut result = Score {
        channel_id: get_str(candidate, "channelId").to_string(),
        eligible: true,
        score: 0,
        reason_codes: Vec::new(),
        recent_ttft_ms: get_i64(candidate, "recentTtftMs"),
        recent_success_bp: get_i64(candidate, "recentSuccessBasisPoints"),
        estimated_cost_micros: get_i64(candidate, "estimatedCostMicrosUsd"),
        pricing_known: get_bool(candidate, "pricingKnown"),
    };
    if !get_bool(candidate, "available") {
        result.eligible = false;
        result.reason_codes.push("unavailable".to_string());
    }
    if get_bool(candidate, "cooldown") {
        result.eligible = false;
        result.reason_codes.push("cooldown".to_string());
    }
    for requirement in get_list(request, "requirements") {
        if get_bool(requirement, "required")
            && !has_capability(
                get_list(candidate, "capabilities"),
                get_str(requirement, "capability"),
            )
        {
            result.eligible = false;
            result.reason_codes.push("missing_capability".to_string());
        }
    }
    let min_balance = get_i64(policy, "minimumBalanceMicrosUsd");
    if min_balance > 0
        && get_bool(candidate, "balanceKnown")
        && get_i64(candidate, "balanceMicrosUsd") < min_balance
    {
        result.eligible = false;
        result.reason_codes.push("insufficient_balance".to_string());
    }
    if !result.eligible {
        return result;
    }
    match get_str(policy, "strategy") {
        "manual" => {
            result.score = 1000 - get_i64(candidate, "configOrder");
            result.reason_codes.push("manual_order".to_string());
        }
        "latency" => {
            result.score = latency_score(result.recent_ttft_ms);
            result.reason_codes.push("latency".to_string());
        }
        "cost" => {
            result.score = cost_score(candidate);
            result.reason_codes.push("cost".to_string());
        }
        "stability" => {
            result.score = result.recent_success_bp;
            result.reason_codes.push("stability".to_string());
        }
        _ => {
            // balanced: latency/cost 0-1000, reliability bp/10, balance %*10,
            // each times its weight.
            let latency = latency_score(result.recent_ttft_ms) * get_i64(policy, "latencyWeight");
            let cost = cost_score(candidate) * get_i64(policy, "costWeight");
            let reliability = result.recent_success_bp / 10 * get_i64(policy, "reliabilityWeight");
            let balance = balance_score(candidate) * 10 * get_i64(policy, "balanceWeight");
            result.score = latency + cost + reliability + balance;
            result.reason_codes.push("balanced".to_string());
        }
    }
    result
}

fn score_json(s: &Score) -> Value {
    let mut out = Map::new();
    out.insert("channelId".to_string(), json!(s.channel_id));
    out.insert("eligible".to_string(), json!(s.eligible));
    out.insert("score".to_string(), json!(s.score));
    out.insert(
        "reasonCodes".to_string(),
        if s.reason_codes.is_empty() {
            Value::Null
        } else {
            json!(s.reason_codes)
        },
    );
    out.insert("recentTtftMs".to_string(), json!(s.recent_ttft_ms));
    out.insert(
        "recentSuccessBasisPoints".to_string(),
        json!(s.recent_success_bp),
    );
    out.insert(
        "estimatedCostMicrosUsd".to_string(),
        json!(s.estimated_cost_micros),
    );
    out.insert("pricingKnown".to_string(), json!(s.pricing_known));
    Value::Object(out)
}

/// Port of `Rank` (`engine.go:195`): score, stable-sort, sha256 decision ID.
pub fn rank(policy: Value, request: Value) -> Result<Value, String> {
    let normalized = normalize_policy(policy).unwrap_or_else(|_| default_policy().unwrap());
    let candidates = get_list(&request, "candidates");
    let scores: Vec<Score> = candidates
        .iter()
        .map(|c| score_candidate(&normalized, &request, c))
        .collect();
    let mut indexed: Vec<(usize, i64, i64, String, bool)> = scores
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                i,
                order_of(candidates, &s.channel_id),
                s.score,
                s.channel_id.clone(),
                s.eligible,
            )
        })
        .collect();
    // Go sort.SliceStable: eligible first, score desc, config order asc,
    // channelId asc, original index last.
    indexed.sort_by(|a, b| {
        b.4.cmp(&a.4)
            .then(b.2.cmp(&a.2))
            .then(a.1.cmp(&b.1))
            .then(a.3.cmp(&b.3))
            .then(a.0.cmp(&b.0))
    });
    let sorted: Vec<Value> = indexed
        .into_iter()
        .map(|(i, ..)| score_json(&scores[i]))
        .collect();
    let mut hasher = Sha256::new();
    hasher.update(format!(
        "{}|{}|{}",
        get_str(&request, "requestHash"),
        get_str(&request, "modelId"),
        get_str(&normalized, "strategy")
    ));
    let digest = hasher.finalize();
    let decision_id = format!("dec-{}", hex::encode(&digest[..8]));
    let mut out = Map::new();
    out.insert("decisionId".to_string(), json!(decision_id));
    out.insert("candidates".to_string(), json!(sorted));
    out.insert(
        "effectiveThinkingEffort".to_string(),
        json!(get_str(&normalized, "maximumThinkingEffort")),
    );
    Ok(Value::Object(out))
}

/// Port of `MergeCandidateMetrics` (`usage.go:56`): overlay snapshot metrics
/// onto base without clearing pricing/capability fields.
pub fn merge_candidate_metrics(base: Value, overlay: Value) -> Result<Value, String> {
    // Only the fields of the candidate shape survive, as they would in a typed struct.
    const FIELDS: [&str; 12] = [
        "channelId",
        "configOrder",
        "available",
        "cooldown",
        "recentTtftMs",
        "recentSuccessBasisPoints",
        "estimatedCostMicrosUsd",
        "pricingKnown",
        "balanceMicrosUsd",
        "balanceKnown",
        "usageRemainingBasisPoints",
        "capabilities",
    ];
    let mut merged = base.as_object().cloned().unwrap_or_default();
    merged.retain(|key, _| FIELDS.contains(&key.as_str()));
    if get_bool(&overlay, "balanceKnown") {
        merged.insert("balanceKnown".to_string(), json!(true));
        merged.insert(
            "balanceMicrosUsd".to_string(),
            json!(get_i64(&overlay, "balanceMicrosUsd")),
        );
    }
    let remaining_bp = get_i64(&overlay, "usageRemainingBasisPoints");
    if remaining_bp > 0 {
        merged.insert("usageRemainingBasisPoints".to_string(), json!(remaining_bp));
    }
    if !get_bool(&overlay, "available") {
        merged.insert("available".to_string(), json!(false));
    }
    let ttft = get_i64(&overlay, "recentTtftMs");
    if ttft > 0 {
        merged.insert("recentTtftMs".to_string(), json!(ttft));
    }
    let success_bp = get_i64(&overlay, "recentSuccessBasisPoints");
    if success_bp > 0 {
        merged.insert("recentSuccessBasisPoints".to_string(), json!(success_bp));
    }
    let cost = get_i64(&overlay, "estimatedCostMicrosUsd");
    if cost > 0 && get_bool(&overlay, "pricingKnown") {
        merged.insert("estimatedCostMicrosUsd".to_string(), json!(cost));
        merged.insert("pricingKnown".to_string(), json!(true));
    }
    Ok(Value::Object(merged))
}
