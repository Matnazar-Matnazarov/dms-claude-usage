//! dms-claude-usage: Claude Code plan limits and local token usage, as one JSON object.
//!
//! * Limits come from the same endpoint Claude Code's `/usage` uses. The OAuth token is
//!   read from ~/.claude/.credentials.json and handed to curl on stdin (`-K -`), so it
//!   never appears in a process list. The token is never refreshed here: refreshing
//!   rotates it and would log Claude Code out.
//! * Token counts come from ~/.claude/projects/**/*.jsonl. Files are append-only, so an
//!   index in ~/.cache remembers how far each file was read; a refresh reads only new lines.
//! * Prices (API-equivalent cost) come from LiteLLM's public price list, cached for a day.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const PRICES_URL: &str = "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const KEEP_DAYS: i64 = 62;
const INDEX_VERSION: u64 = 1;

// ── Dates (UTC timestamps → local calendar days) ──

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// "2026-12-11T12:30:06.507Z" → seconds since the epoch.
fn parse_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let days = days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    Some(days * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

fn day_string(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Local UTC offset in seconds, from `date +%z` (std has no time zone support).
fn local_offset() -> i64 {
    let out = Command::new("date").arg("+%z").output().ok();
    let s = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if s.len() != 5 {
        return 0;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let h: i64 = s[1..3].parse().unwrap_or(0);
    let m: i64 = s[3..5].parse().unwrap_or(0);
    sign * (h * 3600 + m * 60)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ── Token index ──

#[derive(Default, Clone, Copy, PartialEq, Debug)]
struct Counts {
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.input += o.input;
        self.output += o.output;
        self.cache_write += o.cache_write;
        self.cache_read += o.cache_read;
    }
    fn to_json(self) -> Value {
        json!([self.input, self.output, self.cache_write, self.cache_read])
    }
    fn from_json(v: &Value) -> Counts {
        let g = |i: usize| v.get(i).and_then(Value::as_u64).unwrap_or(0);
        Counts { input: g(0), output: g(1), cache_write: g(2), cache_read: g(3) }
    }
    /// Tokens the model actually processed fresh (cache reads are reported apart).
    fn billable(&self) -> u64 {
        self.input + self.output + self.cache_write
    }
}

/// One usage record parsed from a transcript line.
#[derive(Debug, PartialEq)]
struct Record {
    key: u64,
    day: i64,
    model: String,
    counts: Counts,
}

fn hash_key(a: &str, b: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    a.hash(&mut h);
    b.hash(&mut h);
    h.finish()
}

fn parse_line(line: &str, offset: i64) -> Option<Record> {
    // Cheap filter before the JSON parser: most lines are not assistant turns.
    if !line.contains("\"usage\"") || !line.contains("\"assistant\"") {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let msg = v.get("message")?;
    let usage = msg.get("usage")?;
    let model = msg.get("model").and_then(Value::as_str).unwrap_or("unknown");
    if model == "<synthetic>" {
        return None;
    }
    let ts = parse_ts(v.get("timestamp")?.as_str()?)?;
    let u = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    let counts = Counts {
        input: u("input_tokens"),
        output: u("output_tokens"),
        cache_write: u("cache_creation_input_tokens"),
        cache_read: u("cache_read_input_tokens"),
    };
    // Resumed sessions copy earlier turns into new files: count each response once.
    let id = msg.get("id").and_then(Value::as_str).unwrap_or("");
    let req = v.get("requestId").and_then(Value::as_str).unwrap_or("");
    let key = if id.is_empty() && req.is_empty() { hash_key(line, "") } else { hash_key(id, req) };
    Some(Record { key, day: (ts + offset).div_euclid(86400), model: model.to_string(), counts })
}

/// Read lines appended to `path` since `from`. Returns the records and the new offset
/// (only complete lines are consumed, so a line being written is read next time).
fn read_new(path: &Path, from: u64, offset: i64) -> (Vec<Record>, u64) {
    let Ok(mut f) = File::open(path) else { return (Vec::new(), from) };
    if f.seek(SeekFrom::Start(from)).is_err() {
        return (Vec::new(), from);
    }
    let mut r = BufReader::with_capacity(1 << 16, f);
    let mut pos = from;
    let mut out = Vec::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.last() != Some(&b'\n') {
                    break;
                }
                pos += n as u64;
                if let Some(rec) = std::str::from_utf8(&buf).ok().and_then(|l| parse_line(l, offset)) {
                    out.push(rec);
                }
            }
        }
    }
    (out, pos)
}

fn jsonl_files(root: &Path, since: SystemTime) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl") && md.modified().map(|m| m >= since).unwrap_or(true) {
                out.push((p, md.len()));
            }
        }
    }
    out
}

struct Index {
    files: HashMap<String, u64>,
    seen: HashSet<u64>,
    /// day → model → counts
    days: BTreeMap<i64, BTreeMap<String, Counts>>,
}

impl Index {
    fn load(path: &Path) -> Index {
        let empty = Index { files: HashMap::new(), seen: HashSet::new(), days: BTreeMap::new() };
        let Ok(text) = fs::read_to_string(path) else { return empty };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { return empty };
        if v["version"].as_u64() != Some(INDEX_VERSION) {
            return empty;
        }
        let files = v["files"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0))).collect()).unwrap_or_default();
        let seen = v["seen"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
        let mut days = BTreeMap::new();
        if let Some(o) = v["days"].as_object() {
            for (d, models) in o {
                let Ok(d) = d.parse::<i64>() else { continue };
                let m: BTreeMap<String, Counts> = models.as_object().map(|mo| mo.iter().map(|(k, c)| (k.clone(), Counts::from_json(c))).collect()).unwrap_or_default();
                days.insert(d, m);
            }
        }
        Index { files, seen, days }
    }

    fn save(&self, path: &Path) {
        let days: Map<String, Value> = self
            .days
            .iter()
            .map(|(d, m)| (d.to_string(), Value::Object(m.iter().map(|(k, c)| (k.clone(), c.to_json())).collect())))
            .collect();
        let v = json!({ "version": INDEX_VERSION, "files": self.files, "seen": self.seen.iter().collect::<Vec<_>>(), "days": days });
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, v.to_string()).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }

    fn add(&mut self, r: Record) {
        if self.seen.insert(r.key) {
            self.days.entry(r.day).or_default().entry(r.model).or_default().add(&r.counts);
        }
    }

    /// Reads what is new. Returns whether the index changed and needs saving.
    fn update(&mut self, root: &Path, offset: i64) -> bool {
        let horizon = now() - KEEP_DAYS * 86400;
        let since = UNIX_EPOCH + Duration::from_secs(horizon.max(0) as u64);
        let files = jsonl_files(root, since);
        // A file that shrank was rewritten: start over so nothing is counted twice.
        let mut changed = false;
        if files.iter().any(|(p, len)| self.files.get(p.to_string_lossy().as_ref()).is_some_and(|o| *o > *len)) {
            changed = true;
            *self = Index { files: HashMap::new(), seen: HashSet::new(), days: BTreeMap::new() };
        }
        let jobs: Vec<(PathBuf, u64)> = files
            .iter()
            .filter_map(|(p, len)| {
                let from = *self.files.get(p.to_string_lossy().as_ref()).unwrap_or(&0);
                (from < *len).then(|| (p.clone(), from))
            })
            .collect();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
        let chunk = jobs.len().div_ceil(threads).max(1);
        let results: Vec<(String, Vec<Record>, u64)> = std::thread::scope(|s| {
            let handles: Vec<_> = jobs
                .chunks(chunk)
                .map(|part| {
                    s.spawn(move || {
                        part.iter()
                            .map(|(p, from)| {
                                let (recs, pos) = read_new(p, *from, offset);
                                (p.to_string_lossy().into_owned(), recs, pos)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        for (path, recs, pos) in results {
            changed |= self.files.get(&path) != Some(&pos);
            for r in recs {
                self.add(r);
            }
            self.files.insert(path, pos);
        }
        // Forget files that left the window, and days older than it.
        let (files_before, days_before) = (self.files.len(), self.days.len());
        let live: HashSet<String> = files.iter().map(|(p, _)| p.to_string_lossy().into_owned()).collect();
        self.files.retain(|p, _| live.contains(p));
        let first_day = (horizon + offset).div_euclid(86400);
        self.days.retain(|d, _| *d >= first_day);
        if self.seen.len() > 400_000 {
            self.seen.clear(); // bounded memory; duplicates older than this are long counted
            changed = true;
        }
        changed || files_before != self.files.len() || days_before != self.days.len()
    }
}

// ── Prices ──

struct Price {
    input: f64,
    output: f64,
    cache_write: f64,
    cache_read: f64,
}

fn load_prices(cache: &Path) -> HashMap<String, Price> {
    let age = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|e| e.as_secs());
    let download = cache.with_extension("download");
    // A finished background download: keep only the Claude entries (the list is ~5 MB).
    if age(&download).is_some_and(|a| a > 2) {
        if let Some(Value::Object(all)) = fs::read(&download).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            let claude: Map<String, Value> = all.into_iter().filter(|(k, _)| k.starts_with("claude-")).collect();
            if !claude.is_empty() {
                let _ = fs::write(cache, Value::Object(claude).to_string());
            }
            let _ = fs::remove_file(&download);
        } else if age(&download).is_some_and(|a| a > 300) {
            let _ = fs::remove_file(&download); // abandoned partial download
        }
    }
    // Stale or missing: fetch in the background so this run is not held up.
    if age(cache).is_none_or(|a| a > 86400) && !download.exists() {
        let _ = Command::new("curl")
            .args(["-sf", "--max-time", "120", "-o"])
            .arg(&download)
            .arg(PRICES_URL)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    let Ok(text) = fs::read_to_string(cache) else { return HashMap::new() };
    let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) else { return HashMap::new() };
    m.into_iter()
        .filter_map(|(k, v)| {
            let f = |key: &str| v.get(key).and_then(Value::as_f64);
            let input = f("input_cost_per_token")?;
            let output = f("output_cost_per_token")?;
            Some((
                k,
                Price {
                    input,
                    output,
                    cache_write: f("cache_creation_input_token_cost").unwrap_or(input * 1.25),
                    cache_read: f("cache_read_input_token_cost").unwrap_or(input * 0.1),
                },
            ))
        })
        .collect()
}

fn cost(prices: &HashMap<String, Price>, model: &str, c: &Counts) -> Option<f64> {
    let base = model.split('[').next().unwrap_or(model);
    let p = prices.get(base).or_else(|| {
        // "claude-opus-5-5-20261101" → "claude-opus-5-5"
        let trimmed = base.rsplit_once('-').filter(|(_, d)| d.len() == 8 && d.chars().all(|c| c.is_ascii_digit())).map(|(h, _)| h)?;
        prices.get(trimmed)
    })?;
    Some(c.input as f64 * p.input + c.output as f64 * p.output + c.cache_write as f64 * p.cache_write + c.cache_read as f64 * p.cache_read)
}

// ── Plan limits ──

/// Claude Code's version, for the User-Agent. `claude --version` starts a whole runtime,
/// so the answer is kept for a day.
fn claude_version(cache: &Path) -> String {
    let fresh = fs::metadata(cache).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() < 86400);
    if let Some(v) = fresh.then(|| fs::read_to_string(cache).ok()).flatten().filter(|v| !v.is_empty()) {
        return v;
    }
    let found = Command::new("claude")
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().map(str::to_string));
    match found {
        Some(v) => {
            let _ = fs::write(cache, &v);
            v
        }
        None => "2.0.0".into(),
    }
}

fn fetch_limits(cred_path: &Path, cache: &Path, max_age: i64) -> Value {
    if let Ok(text) = fs::read_to_string(cache) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if now() - v["fetched"].as_i64().unwrap_or(0) < max_age {
                return v;
            }
        }
    }
    let creds: Value = fs::read_to_string(cred_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let oauth = &creds["claudeAiOauth"];
    let plan = oauth["subscriptionType"].as_str().unwrap_or("").to_string();
    let Some(token) = oauth["accessToken"].as_str().filter(|t| !t.is_empty()) else {
        return json!({ "error": "Not signed in to Claude Code", "plan": plan });
    };
    if oauth["expiresAt"].as_i64().is_some_and(|e| e / 1000 < now()) {
        return json!({ "error": "Session expired: open Claude Code to renew it", "plan": plan });
    }
    if token.contains(['"', '\n', '\r', '\\']) {
        return json!({ "error": "Unexpected token format", "plan": plan });
    }
    let version = claude_version(&cache.with_file_name("version"));
    let child = Command::new("curl")
        .args(["-s", "--max-time", "8", "-w", "\n%{http_code}", "-K", "-"])
        .args(["-H", "anthropic-beta: oauth-2025-04-20", "-H", &format!("User-Agent: claude-code/{version}"), USAGE_URL])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return json!({ "error": "curl not found", "plan": plan }) };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "header = \"Authorization: Bearer {token}\"");
    }
    let out = child.wait_with_output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let (body, code) = out.rsplit_once('\n').unwrap_or(("", "000"));
    let result = match (code, serde_json::from_str::<Value>(body)) {
        ("200", Ok(v)) => {
            let mut limits = Vec::new();
            if let Some(o) = v.as_object() {
                for (key, label) in [("five_hour", "Session (5 h)"), ("seven_day", "Week"), ("seven_day_opus", "Week · Opus"), ("seven_day_sonnet", "Week · Sonnet")] {
                    if let Some(l) = o.get(key).filter(|l| l.is_object()) {
                        let util = l["utilization_precise"].as_f64().or_else(|| l["utilization"].as_f64()).unwrap_or(0.0);
                        let resets = l["resets_at"].as_str().and_then(parse_ts).unwrap_or(0);
                        limits.push(json!({ "key": key, "label": label, "used": util, "resets": resets }));
                    }
                }
            }
            json!({ "plan": plan, "limits": limits, "fetched": now() })
        }
        ("429", _) => json!({ "error": "Rate limited, retrying later", "plan": plan }),
        ("401", _) | ("403", _) => json!({ "error": "Session expired: open Claude Code to renew it", "plan": plan }),
        ("000", _) => json!({ "error": "Offline", "plan": plan }),
        (c, _) => json!({ "error": format!("Usage API returned {c}"), "plan": plan }),
    };
    if result.get("error").is_none() {
        let _ = fs::write(cache, result.to_string());
    } else if let Ok(text) = fs::read_to_string(cache) {
        // Keep showing the last good numbers, marked stale.
        if let Ok(mut old) = serde_json::from_str::<Value>(&text) {
            old["stale"] = result["error"].clone();
            return old;
        }
    }
    result
}

// ── Report ──

fn report(idx: &Index, prices: &HashMap<String, Price>, offset: i64, limits: Value) -> Value {
    let today = (now() + offset).div_euclid(86400);
    let (y, m, _) = civil_from_days(today);
    let month_start = days_from_civil(y, m, 1);
    let week_start = today - (today + 3).rem_euclid(7); // Monday (1970-01-01 was a Thursday)

    let mut periods = [(today, Counts::default(), 0.0), (week_start, Counts::default(), 0.0), (month_start, Counts::default(), 0.0)];
    let mut models: BTreeMap<String, (Counts, f64)> = BTreeMap::new();
    let mut daily = Vec::new();
    let mut priced = true;
    for d in (today - 13)..=today {
        let mut dc = Counts::default();
        let mut dcost = 0.0;
        if let Some(day) = idx.days.get(&d) {
            for (model, c) in day {
                dc.add(c);
                let cst = cost(prices, model, c);
                priced &= cst.is_some();
                dcost += cst.unwrap_or(0.0);
            }
        }
        daily.push(json!({ "date": day_string(d), "tokens": dc.billable(), "cacheRead": dc.cache_read, "cost": dcost }));
    }
    for (d, day) in idx.days.range(month_start.min(week_start)..=today) {
        for (model, c) in day {
            let cst = cost(prices, model, c).unwrap_or(0.0);
            for p in periods.iter_mut() {
                if *d >= p.0 {
                    p.1.add(c);
                    p.2 += cst;
                }
            }
            if *d >= month_start {
                let e = models.entry(model.clone()).or_default();
                e.0.add(c);
                e.1 += cst;
            }
        }
    }
    let period = |p: &(i64, Counts, f64)| json!({ "tokens": p.1.billable(), "input": p.1.input, "output": p.1.output, "cacheWrite": p.1.cache_write, "cacheRead": p.1.cache_read, "cost": p.2 });
    let mut model_list: Vec<Value> = models.iter().map(|(m, (c, cst))| json!({ "model": m, "tokens": c.billable(), "cost": cst })).collect();
    model_list.sort_by(|a, b| b["tokens"].as_u64().cmp(&a["tokens"].as_u64()));
    json!({
        "plan": limits["plan"],
        "limits": limits.get("limits").cloned().unwrap_or(json!([])),
        "error": limits.get("error").cloned().unwrap_or(Value::Null),
        "stale": limits.get("stale").cloned().unwrap_or(Value::Null),
        "today": period(&periods[0]),
        "week": period(&periods[1]),
        "month": period(&periods[2]),
        "daily": daily,
        "models": model_list,
        "priced": priced && !prices.is_empty(),
        "updated": now(),
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("dms-claude-usage {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let max_age: i64 = args.iter().position(|a| a == "--max-age").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok()).unwrap_or(60);
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let claude_dir = std::env::var("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|_| home.join(".claude"));
    let cache_dir = std::env::var("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|_| home.join(".cache")).join("dms-claude-usage");
    let _ = fs::create_dir_all(&cache_dir);
    let offset = local_offset();

    // Limits (network) and the transcript scan (disk) run side by side.
    let (limits, idx) = std::thread::scope(|s| {
        let lim = s.spawn(|| fetch_limits(&claude_dir.join(".credentials.json"), &cache_dir.join("limits.json"), max_age));
        let index_path = cache_dir.join("index.json");
        let mut idx = Index::load(&index_path);
        // The index can be megabytes: write it only when a transcript moved.
        if idx.update(&claude_dir.join("projects"), offset) {
            idx.save(&index_path);
        }
        (lim.join().unwrap_or(Value::Null), idx)
    });
    let prices = load_prices(&cache_dir.join("prices.json"));
    println!("{}", report(&idx, &prices, offset, limits));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 11), 20798);
        for d in [-1000, 0, 19000, 20798, 30000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(day_string(20798), "2026-12-11");
    }

    #[test]
    fn parses_timestamps() {
        assert_eq!(parse_ts("1970-01-02T00:00:01.000Z"), Some(86401));
        assert_eq!(parse_ts("2026-12-11T19:29:59.748745+00:00"), Some(20798 * 86400 + 19 * 3600 + 29 * 60 + 59));
        assert_eq!(parse_ts("nope"), None);
    }

    #[test]
    fn parses_usage_lines_and_local_day() {
        let line = r#"{"type":"assistant","timestamp":"2026-12-11T20:30:00.000Z","requestId":"req_1","message":{"id":"msg_1","model":"claude-opus-5-5","usage":{"input_tokens":2,"output_tokens":248,"cache_creation_input_tokens":100,"cache_read_input_tokens":50}}}"#;
        let r = parse_line(line, 5 * 3600).unwrap();
        assert_eq!(r.model, "claude-opus-5-5");
        assert_eq!(r.counts, Counts { input: 2, output: 248, cache_write: 100, cache_read: 50 });
        assert_eq!(r.counts.billable(), 350);
        assert_eq!(day_string(r.day), "2026-12-12"); // 20:30 UTC is past midnight at +05:00
        assert!(parse_line(r#"{"type":"user","message":"hi"}"#, 0).is_none());
        assert!(parse_line(&line.replace("claude-opus-5-5", "<synthetic>"), 0).is_none());
    }

    #[test]
    fn dedupes_repeated_responses() {
        let mut idx = Index { files: HashMap::new(), seen: HashSet::new(), days: BTreeMap::new() };
        let mk = || Record { key: 7, day: 1, model: "m".into(), counts: Counts { input: 1, output: 1, cache_write: 0, cache_read: 0 } };
        idx.add(mk());
        idx.add(mk());
        assert_eq!(idx.days[&1]["m"].billable(), 2);
    }

    #[test]
    fn reads_only_complete_new_lines() {
        let dir = std::env::temp_dir().join(format!("dcu-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.jsonl");
        let line = r#"{"type":"assistant","timestamp":"2026-12-11T10:00:00Z","requestId":"r","message":{"id":"m","model":"x","usage":{"input_tokens":1,"output_tokens":1}}}"#;
        fs::write(&p, format!("{line}\n{{\"partial\"")).unwrap();
        let (recs, pos) = read_new(&p, 0, 0);
        assert_eq!(recs.len(), 1);
        assert_eq!(pos as usize, line.len() + 1);
        let (recs, pos2) = read_new(&p, pos, 0);
        assert!(recs.is_empty());
        assert_eq!(pos2, pos);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unchanged_transcripts_need_no_save() {
        let dir = std::env::temp_dir().join(format!("dcu-idx-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.jsonl"), "{}\n").unwrap();
        let mut idx = Index { files: HashMap::new(), seen: HashSet::new(), days: BTreeMap::new() };
        assert!(idx.update(&dir, 0));
        assert!(!idx.update(&dir, 0));
        fs::write(dir.join("a.jsonl"), "{}\n{}\n").unwrap();
        assert!(idx.update(&dir, 0));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prices_with_date_suffix() {
        let mut prices = HashMap::new();
        prices.insert("claude-x-1".to_string(), Price { input: 1.0, output: 2.0, cache_write: 3.0, cache_read: 4.0 });
        let c = Counts { input: 1, output: 1, cache_write: 1, cache_read: 1 };
        assert_eq!(cost(&prices, "claude-x-1-20260101", &c), Some(10.0));
        assert_eq!(cost(&prices, "claude-x-1[1m]", &c), Some(10.0));
        assert_eq!(cost(&prices, "other", &c), None);
    }
}
