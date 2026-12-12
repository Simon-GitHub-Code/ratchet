use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::json::{JsonValue, escape_json_string, parse_json};
use crate::pipeline::{civil_from_days, git_run, git_trimmed};
use crate::telemetry::{
    TelemetryEvent, TelemetryPayload, append_event, default_telemetry_dir, infer_repo_name,
    now_epoch_secs,
};

pub const TELEMETRY_SIGNALS: [&str; 3] = ["traces", "metrics", "logs"];
const FAST_EXPORT: [(&str, &str); 3] = [
    ("OTEL_BSP_SCHEDULE_DELAY", "200"),
    ("OTEL_BLRP_SCHEDULE_DELAY", "200"),
    ("OTEL_METRIC_EXPORT_INTERVAL", "500"),
];
const VERDICT_SCHEMA: u64 = 1;
const RUN_TIME_FILE: &str = ".ratchet/run-time.json";
const TIMING_FILE: &str = ".ratchet/timing.jsonl";

type SignalBlock = (Option<String>, usize);

#[derive(Debug, Clone)]
pub struct TelemetrySinkOptions {
    pub service: String,
    pub require: Vec<String>,
    pub wait_secs: f64,
    pub port: u16,
    pub telemetry_dir: Option<PathBuf>,
    pub command: Vec<String>,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetrySinkOutcome {
    pub exit_code: i32,
    pub lines: Vec<String>,
}

fn decode_varint(data: &[u8], mut pos: usize) -> Result<(u64, usize), String> {
    let mut value: u64 = 0;
    let mut shift: u32 = 0;
    while pos < data.len() {
        let byte = data[pos];
        pos += 1;
        if shift < 64 {
            value |= u64::from(byte & 0x7F) << shift;
        }
        if byte < 0x80 {
            return Ok((value, pos));
        }
        shift = shift.saturating_add(7);
    }
    Err(String::from("truncated varint"))
}

fn decode_fields(data: &[u8]) -> Result<Vec<(u64, &[u8])>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let (key, next_pos) = decode_varint(data, pos)?;
        pos = next_pos;
        let number = key >> 3;
        let wire = key & 7;
        match wire {
            2 => {
                let (size_u64, body_start) = decode_varint(data, pos)?;
                let size = usize::try_from(size_u64).unwrap_or(usize::MAX);
                let end = body_start.saturating_add(size);
                if end > data.len() {
                    return Err(String::from("truncated field"));
                }
                out.push((number, &data[body_start..end]));
                pos = end;
            }
            0 => {
                let (_, after) = decode_varint(data, pos)?;
                pos = after;
            }
            1 => {
                pos = pos.saturating_add(8);
            }
            5 => {
                pos = pos.saturating_add(4);
            }
            _ => return Err(format!("unknown wire type {wire}")),
        }
    }
    Ok(out)
}

fn proto_service_name(resource: &[u8]) -> Result<Option<String>, String> {
    for (number, pair) in decode_fields(resource)? {
        if number != 1 {
            continue;
        }
        let mut key_bytes: Option<&[u8]> = None;
        let mut val_bytes: Option<&[u8]> = None;
        for (inner, payload) in decode_fields(pair)? {
            if inner == 1 {
                key_bytes = Some(payload);
            } else if inner == 2 {
                val_bytes = Some(payload);
            }
        }
        if key_bytes == Some(b"service.name") {
            let mut string_val: &[u8] = b"";
            for (inner, payload) in decode_fields(val_bytes.unwrap_or(b""))? {
                if inner == 1 {
                    string_val = payload;
                }
            }
            return Ok(Some(String::from_utf8_lossy(string_val).into_owned()));
        }
    }
    Ok(None)
}

/// Parse OTLP protobuf payload into `(service_name, record_count)` blocks.
///
/// # Errors
/// Returns an error string when protobuf wire decoding fails.
pub fn proto_blocks(data: &[u8]) -> Result<Vec<SignalBlock>, String> {
    let mut blocks = Vec::new();
    for (number, block) in decode_fields(data)? {
        if number != 1 {
            continue;
        }
        let mut name = None;
        let mut count = 0usize;
        for (inner, payload) in decode_fields(block)? {
            if inner == 1 {
                name = proto_service_name(payload)?;
            } else if inner == 2 {
                count += decode_fields(payload)?
                    .into_iter()
                    .filter(|(field, _)| *field == 2)
                    .count();
            }
        }
        blocks.push((name, count));
    }
    Ok(blocks)
}

/// Parse OTLP JSON payload into `(service_name, record_count)` blocks.
///
/// # Errors
/// Returns an error string when JSON parsing fails.
pub fn json_blocks(signal: &str, data: &[u8]) -> Result<Vec<SignalBlock>, String> {
    let (top, scope, record) = match signal {
        "traces" => ("resourceSpans", "scopeSpans", "spans"),
        "metrics" => ("resourceMetrics", "scopeMetrics", "metrics"),
        _ => ("resourceLogs", "scopeLogs", "logRecords"),
    };
    let text = std::str::from_utf8(data).map_err(|e| format!("invalid UTF-8: {e}"))?;
    let parsed = parse_json(text).map_err(|e| e.to_string())?;
    let mut blocks = Vec::new();
    let Some(items) = parsed.get(top).and_then(JsonValue::as_array) else {
        return Ok(blocks);
    };
    for block in items {
        let mut name = None;
        if let Some(attrs) = block
            .get("resource")
            .and_then(|r| r.get("attributes"))
            .and_then(JsonValue::as_array)
        {
            for attr in attrs {
                if attr.get("key").and_then(JsonValue::as_str) == Some("service.name") {
                    name = attr
                        .get("value")
                        .and_then(|v| v.get("stringValue"))
                        .and_then(JsonValue::as_str)
                        .map(str::to_owned);
                }
            }
        }
        let count: usize = block
            .get(scope)
            .and_then(JsonValue::as_array)
            .map_or(0, |parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get(record).and_then(JsonValue::as_array))
                    .map(<[JsonValue]>::len)
                    .sum()
            });
        blocks.push((name, count));
    }
    Ok(blocks)
}

struct SinkState {
    blocks: BTreeMap<String, Vec<SignalBlock>>,
    rejected: Vec<String>,
}

impl SinkState {
    fn new() -> Self {
        let mut blocks = BTreeMap::new();
        for sig in TELEMETRY_SIGNALS {
            blocks.insert(String::from(sig), Vec::new());
        }
        Self {
            blocks,
            rejected: Vec::new(),
        }
    }

    fn judge(&self, required: &[String], service: &str) -> Vec<String> {
        let mut problems = Vec::new();
        for name in required {
            let empty = Vec::new();
            let seen = self.blocks.get(name).unwrap_or(&empty);
            if seen.is_empty() {
                problems.push(format!("{name}: nothing arrived at the sink"));
            } else if !seen.iter().any(|(_, count)| *count > 0) {
                problems.push(format!("{name}: only empty exports arrived"));
            } else if !seen
                .iter()
                .any(|(who, count)| who.as_deref() == Some(service) && *count > 0)
            {
                let mut named: Vec<String> = seen
                    .iter()
                    .map(|(who, _)| {
                        who.as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("(no service.name)")
                            .to_owned()
                    })
                    .collect();
                named.sort();
                named.dedup();
                let formatted = named
                    .iter()
                    .map(|n| format!("'{n}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                problems.push(format!(
                    "{name}: arrived for service.name [{formatted}], expected '{service}'"
                ));
            }
        }
        problems.extend(self.rejected.iter().cloned());
        problems
    }
}

fn read_chunked_body(reader: &mut dyn BufRead) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return Err(String::from("unexpected EOF in chunked body"));
        }
        let hex_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_str, 16)
            .map_err(|_| format!("invalid chunk size '{hex_str}'"))?;
        if size == 0 {
            let mut trailer = String::new();
            let _ = reader.read_line(&mut trailer);
            break;
        }
        let mut chunk = vec![0u8; size];
        if reader.read_exact(&mut chunk).is_err() {
            return Err(String::from("truncated chunk"));
        }
        body.extend_from_slice(&chunk);
        let mut crlf = String::new();
        let _ = reader.read_line(&mut crlf);
    }
    Ok(body)
}

fn write_stdin<W: Write>(stdin: Option<W>, data: &[u8]) {
    if let Some(mut w) = stdin {
        let _ = w.write_all(data);
    }
}

fn gunzip_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    let out = Command::new("gzip")
        .arg("-dc")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            write_stdin(child.stdin.take(), data);
            child.wait_with_output()
        });
    match out {
        Ok(o) if o.status.success() => Ok(o.stdout),
        _ => Err(String::from("invalid gzip stream")),
    }
}

fn write_http_response(mut stream: &TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_sink_connection(stream: &TcpStream, state: &Arc<Mutex<SinkState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    handle_sink_stream(stream, BufReader::new(stream), state);
}

fn handle_sink_stream(
    stream: &TcpStream,
    mut reader: BufReader<&TcpStream>,
    state: &Arc<Mutex<SinkState>>,
) {
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    if method != "POST" {
        write_http_response(stream, "405 Method Not Allowed", "text/plain", b"");
        return;
    }
    let path = raw_path.split('?').next().unwrap_or("");
    let signal = match path {
        "/v1/traces" => "traces",
        "/v1/metrics" => "metrics",
        "/v1/logs" => "logs",
        _ => {
            write_http_response(stream, "404 Not Found", "text/plain", b"");
            return;
        }
    };
    let content_type = headers.get("content-type").map_or("", String::as_str);
    let is_json = content_type.to_ascii_lowercase().contains("json");
    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let is_gzip = headers
        .get("content-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
    let raw_body = if is_chunked {
        read_chunked_body(&mut reader)
    } else {
        let len = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map(|()| buf)
            .map_err(|e| format!("truncated body: {e}"))
    };
    let decoded = raw_body
        .and_then(|b| if is_gzip { gunzip_bytes(&b) } else { Ok(b) })
        .and_then(|b| {
            if is_json {
                json_blocks(signal, &b)
            } else {
                proto_blocks(&b)
            }
        });
    match decoded {
        Ok(blocks) => {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .blocks
                .entry(signal.to_owned())
                .or_default()
                .extend(blocks);
            let reply_ct = if content_type.is_empty() {
                "application/x-protobuf"
            } else {
                content_type
            };
            let reply_body = if is_json { &b"{}"[..] } else { &b""[..] };
            write_http_response(stream, "200 OK", reply_ct, reply_body);
        }
        Err(err) => {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .rejected
                .push(format!("{signal}: an export could not be read: {err}"));
            write_http_response(stream, "400 Bad Request", "text/plain", b"");
        }
    }
}

fn exporter_env(port: u16) -> BTreeMap<String, String> {
    let own: BTreeSet<String> = TELEMETRY_SIGNALS
        .iter()
        .map(|s| format!("OTEL_EXPORTER_OTLP_{}_ENDPOINT", s.to_ascii_uppercase()))
        .collect();
    let mut env: BTreeMap<String, String> =
        std::env::vars().filter(|(k, _)| !own.contains(k)).collect();
    env.insert(
        String::from("OTEL_EXPORTER_OTLP_ENDPOINT"),
        format!("http://127.0.0.1:{port}"),
    );
    env.entry(String::from("OTEL_EXPORTER_OTLP_PROTOCOL"))
        .or_insert_with(|| String::from("http/protobuf"));
    for (k, v) in FAST_EXPORT {
        env.entry(String::from(k))
            .or_insert_with(|| String::from(v));
    }
    env
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn run_telemetry_sink(opts: &TelemetrySinkOptions) -> TelemetrySinkOutcome {
    let Some((prog, rest)) = opts.command.split_first() else {
        return TelemetrySinkOutcome {
            exit_code: 2,
            lines: vec![String::from("telemetry_sink: missing command after --")],
        };
    };
    let listener = match TcpListener::bind(("127.0.0.1", opts.port)) {
        Ok(l) => l,
        Err(err) => {
            return TelemetrySinkOutcome {
                exit_code: 1,
                lines: vec![format!("telemetry_sink: cannot bind listener: {err}")],
            };
        }
    };
    let bound_port = listener.local_addr().map_or(opts.port, |a| a.port());
    let _ = listener.set_nonblocking(true);

    let state = Arc::new(Mutex::new(SinkState::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let state_bg = Arc::clone(&state);
    let stop_bg = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let st = Arc::clone(&state_bg);
                    let _ = stream.set_nonblocking(false);
                    handle_sink_connection(&stream, &st);
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    });

    let started = Instant::now();
    let mut problems = Vec::new();
    let envs = exporter_env(bound_port);
    match Command::new(prog)
        .args(rest)
        .current_dir(&opts.cwd)
        .env_clear()
        .envs(&envs)
        .status()
    {
        Ok(st) if !st.success() => {
            let code = st.code().unwrap_or(1);
            problems.push(format!("`{}` exited {code}", opts.command.join(" ")));
        }
        Ok(_) => {}
        Err(err) => {
            problems.push(format!("cannot run `{prog}`: {err}"));
        }
    }

    let deadline = Instant::now() + Duration::from_secs_f64(opts.wait_secs.max(0.0));
    while Instant::now() < deadline {
        let missing = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .judge(&opts.require, &opts.service);
        if missing.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    problems.extend(
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .judge(&opts.require, &opts.service),
    );

    if opts.telemetry_dir.is_some()
        || std::env::var("RATCHET_TELEMETRY_ENABLED").as_deref() == Ok("1")
    {
        let dest = opts
            .telemetry_dir
            .clone()
            .unwrap_or_else(default_telemetry_dir);
        let event = TelemetryEvent {
            version: 1,
            ts: now_epoch_secs(),
            payload: TelemetryPayload::GateRun {
                repo: infer_repo_name(&opts.cwd),
                branch: String::new(),
                gate: String::from("telemetry-sink"),
                tier: String::from("1"),
                status: String::from(if problems.is_empty() { "pass" } else { "fail" }),
                duration_s: (started.elapsed().as_secs_f64() * 10_000.0).round() / 10_000.0,
                cache_hit: None,
                caught_defect: !problems.is_empty(),
            },
        };
        let _ = append_event(&dest, &event);
    }

    if problems.is_empty() {
        TelemetrySinkOutcome {
            exit_code: 0,
            lines: vec![format!(
                "telemetry_sink: {} arrived for service.name '{}'",
                opts.require.join(", "),
                opts.service
            )],
        }
    } else {
        TelemetrySinkOutcome {
            exit_code: 1,
            lines: problems
                .into_iter()
                .map(|p| format!("telemetry_sink: {p}"))
                .collect(),
        }
    }
}

#[must_use]
pub fn format_utc_iso(epoch_secs: u64) -> String {
    let days = epoch_secs / 86_400;
    let rem = epoch_secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

#[allow(clippy::cast_possible_wrap)]
fn days_from_civil(year: i64, month: u64, day: u64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let d = day as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[must_use]
pub fn parse_utc_iso(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    let year: i64 = raw[0..4].parse().ok()?;
    let month: u64 = raw[5..7].parse().ok()?;
    let day: u64 = raw[8..10].parse().ok()?;
    let hour: i64 = raw[11..13].parse().ok()?;
    let min: i64 = raw[14..16].parse().ok()?;
    let sec: i64 = raw[17..19].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn spell_duration(seconds: f64) -> String {
    let total = seconds.round() as i64;
    let hours = total / 3_600;
    let rest = total % 3_600;
    let minutes = rest / 60;
    let secs = rest % 60;
    let mut parts = Vec::new();
    if hours != 0 {
        parts.push(format!("{hours}h"));
    }
    if hours != 0 || minutes != 0 {
        parts.push(format!("{minutes}m"));
    }
    parts.push(format!("{secs}s"));
    parts.join(" ")
}

fn read_stamps(root: &Path) -> Vec<(String, JsonValue)> {
    let Ok(text) = fs::read_to_string(root.join(RUN_TIME_FILE)) else {
        return Vec::new();
    };
    parse_json(&text)
        .ok()
        .and_then(|v| v.as_object().map(<[(String, JsonValue)]>::to_vec))
        .unwrap_or_default()
}

fn write_stamps(root: &Path, pairs: Vec<(String, JsonValue)>) {
    let _ = fs::create_dir_all(root.join(".ratchet"));
    let _ = fs::write(root.join(RUN_TIME_FILE), JsonValue::Object(pairs).to_json());
}

fn now_utc_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_utc_iso(secs)
}

pub fn stamp_run_start(root: &Path, branch: Option<&str>) {
    let resolved_branch = branch.map_or_else(
        || git_trimmed(root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default(),
        str::to_owned,
    );
    let held = read_stamps(root);
    let same_branch = held
        .iter()
        .find(|(k, _)| k == "branch")
        .and_then(|(_, v)| v.as_str())
        == Some(resolved_branch.as_str());
    let has_start = held.iter().any(|(k, _)| k == "start");
    let has_end = held.iter().any(|(k, _)| k == "end");
    if same_branch && has_start && !has_end {
        return;
    }
    write_stamps(
        root,
        vec![
            (String::from("branch"), JsonValue::Str(resolved_branch)),
            (String::from("start"), JsonValue::Str(now_utc_iso())),
        ],
    );
}

pub fn stamp_run_end(root: &Path) {
    let mut held = read_stamps(root);
    held.retain(|(k, _)| k != "end");
    held.push((String::from("end"), JsonValue::Str(now_utc_iso())));
    write_stamps(root, held);
}

fn extract_justfile_var_list(justfile: &str, var_name: &str) -> Vec<String> {
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    for line in justfile.lines() {
        let trimmed = line.trim();
        if let Some((lhs, rhs)) = trimmed.split_once(":=") {
            vars.insert(lhs.trim().to_owned(), rhs.trim().to_owned());
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![var_name.to_owned()];
    let mut visited = BTreeSet::new();
    while let Some(name) = stack.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let Some(expr) = vars.get(&name) else {
            continue;
        };
        for part in expr.split('+') {
            let token = part.trim();
            if let Some(inner) = token
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            {
                for word in inner.split_whitespace() {
                    out.push(word.to_owned());
                }
            } else if vars.contains_key(token) {
                stack.push(token.to_owned());
            }
        }
    }
    out
}

fn check_gates_in_justfile(root: &Path) -> BTreeSet<String> {
    let text = fs::read_to_string(root.join("justfile"))
        .or_else(|_| fs::read_to_string(root.join("Justfile")))
        .unwrap_or_default();
    let mut gates = BTreeSet::new();
    for var in ["tier0_gates", "tier1_gates"] {
        for g in extract_justfile_var_list(&text, var) {
            gates.insert(g);
        }
    }
    gates
}

struct TierTimingRow {
    at: String,
    seconds: f64,
    status: String,
    tree: String,
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn run_time_line(root: &Path) -> String {
    let held = read_stamps(root);
    let start_str = held
        .iter()
        .find(|(k, _)| k == "start")
        .and_then(|(_, v)| v.as_str());
    let end_str = held
        .iter()
        .find(|(k, _)| k == "end")
        .and_then(|(_, v)| v.as_str());
    let Some(start_s) = start_str.and_then(parse_utc_iso) else {
        return String::from("run time: not measured, since the run has no start stamp");
    };
    let Some(end_s) = end_str.and_then(parse_utc_iso) else {
        return String::from("run time: not measured, since the run has no end stamp");
    };
    let took = spell_duration((end_s - start_s) as f64);
    let gates = check_gates_in_justfile(root);
    if gates.is_empty() {
        return format!(
            "run time: {took}; check runs not counted, since the justfile names no gates for `check`"
        );
    }
    let start_bound = start_str.unwrap_or("");
    let end_bound = end_str.unwrap_or("");
    let timing_text = fs::read_to_string(root.join(TIMING_FILE)).unwrap_or_default();
    let mut runs = Vec::new();
    for line in timing_text.lines() {
        let Ok(val) = parse_json(line) else {
            continue;
        };
        if val.get("kind").and_then(JsonValue::as_str) != Some("tier") {
            continue;
        }
        let row_gates: BTreeSet<String> = val
            .get("gates")
            .and_then(JsonValue::as_array)
            .map_or_else(BTreeSet::new, |arr| {
                arr.iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_owned)
                    .collect()
            });
        if row_gates != gates {
            continue;
        }
        let Some(at) = val.get("at").and_then(JsonValue::as_str) else {
            continue;
        };
        if at < start_bound || at > end_bound {
            continue;
        }
        let Some(seconds) = val.get("seconds").and_then(JsonValue::as_f64) else {
            continue;
        };
        let status = val
            .get("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        let tree = val
            .get("tree")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        runs.push(TierTimingRow {
            at: at.to_owned(),
            seconds,
            status,
            tree,
        });
    }
    if runs.is_empty() {
        return format!("run time: {took}; check did not run");
    }
    let total_secs = spell_duration(runs.iter().map(|r| r.seconds).sum());
    if runs.len() == 1 {
        return format!("run time: {took}; check ran once, {total_secs}");
    }
    let repeats = runs
        .iter()
        .filter(|row| {
            row.tree != "no-tree"
                && runs.iter().any(|earlier| {
                    earlier.status == "green" && earlier.tree == row.tree && earlier.at < row.at
                })
        })
        .count();
    let tail = if repeats > 0 {
        format!("{repeats} of them ran")
    } else {
        String::from("none ran")
    };
    format!(
        "run time: {took}; check ran {} times, {total_secs} in all; {tail} on a tree a green check had already covered",
        runs.len()
    )
}

#[must_use]
pub fn extract_criteria(body: &[u8], heading: &[u8]) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = body.iter().copied().filter(|&b| b != b'\r').collect();
    let mut kept = Vec::new();
    let mut inside = false;
    let mut found = false;
    for line in cleaned.split(|&b| b == b'\n') {
        if line.starts_with(b"## ") {
            inside = line == heading;
            found = found || inside;
        }
        if inside && line.iter().any(|&b| b != b' ' && b != b'\t') {
            kept.extend_from_slice(line);
            kept.push(b'\n');
        }
    }
    found.then_some(kept)
}

#[must_use]
pub fn run_criteria_digest(
    heading: &str,
    body: &[u8],
    source: &str,
    cwd: &Path,
) -> (i32, Vec<u8>, Option<String>) {
    run_criteria_digest_with_git(heading, body, source, cwd, "git")
}

fn run_criteria_digest_with_git(
    heading: &str,
    body: &[u8],
    source: &str,
    cwd: &Path,
    git_bin: &str,
) -> (i32, Vec<u8>, Option<String>) {
    if body.is_empty() {
        return (
            2,
            Vec::new(),
            Some(format!("criteria digest: the body on {source} is empty")),
        );
    }
    let Some(text) = extract_criteria(body, heading.as_bytes()) else {
        return (
            3,
            Vec::new(),
            Some(format!("criteria digest: the body has no `{heading}` line")),
        );
    };
    let mut child = match Command::new(git_bin)
        .args(["hash-object", "--stdin"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            return (
                2,
                Vec::new(),
                Some(format!("criteria digest: git cannot be run: {err}")),
            );
        }
    };
    write_stdin(child.stdin.take(), &text);
    let (ok, stdout, code) = child
        .wait_with_output()
        .map_or((false, Vec::new(), 1), |o| {
            (o.status.success(), o.stdout, o.status.code().unwrap_or(1))
        });
    if ok {
        (0, stdout, None)
    } else {
        (
            2,
            Vec::new(),
            Some(format!("criteria digest: git hash-object exited {code}")),
        )
    }
}

#[must_use]
pub fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.split('-').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn write_sorted_json_pretty(value: &JsonValue, indent: usize, out: &mut String) {
    match value {
        JsonValue::Null
        | JsonValue::Bool(_)
        | JsonValue::I64(_)
        | JsonValue::U64(_)
        | JsonValue::Float(_)
        | JsonValue::Str(_) => {
            out.push_str(&value.to_json());
        }
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            let pad = " ".repeat(indent + 2);
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&pad);
                write_sorted_json_pretty(item, indent + 2, out);
            }
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            out.push(']');
        }
        JsonValue::Object(pairs) => {
            if pairs.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut sorted: BTreeMap<&str, &JsonValue> = BTreeMap::new();
            for (k, v) in pairs {
                sorted.insert(k.as_str(), v);
            }
            out.push_str("{\n");
            let pad = " ".repeat(indent + 2);
            for (idx, (k, v)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    out.push_str(",\n");
                }
                let _ = write!(out, "{pad}{}: ", escape_json_string(k));
                write_sorted_json_pretty(v, indent + 2, out);
            }
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            out.push('}');
        }
    }
}

#[must_use]
pub fn format_sorted_json_pretty(value: &JsonValue) -> String {
    let mut out = String::new();
    write_sorted_json_pretty(value, 0, &mut out);
    out
}

fn reviewed_tree(root: &Path, head: &str, record_rel: &str) -> Option<String> {
    let scratch = std::env::temp_dir().join(format!(
        "ratchet-rec-idx-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = fs::create_dir_all(&scratch);
    let idx_path = scratch.join("index");
    let run_with_idx = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_INDEX_FILE", &idx_path)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let r1 = run_with_idx(&["read-tree", head]);
    let r2 = run_with_idx(&["update-index", "--force-remove", "--", record_rel]);
    let r3 = run_with_idx(&["write-tree"]);
    let _ = fs::remove_dir_all(&scratch);
    if r1.is_some() && r2.is_some() {
        r3.filter(|t| !t.is_empty())
    } else {
        None
    }
}

fn dirty_paths_except(root: &Path, record_rel: &str) -> Vec<String> {
    let raw = git_run(
        root,
        &[
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )
    .unwrap_or_default();
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for entry in raw.split('\0') {
        if entry.len() > 3 {
            let rel = &entry[3..];
            if rel != record_rel {
                paths.insert(rel.to_owned());
            }
        }
    }
    paths.into_iter().collect()
}

#[must_use]
pub fn record_merge_verdict(root: &Path, head: &str, raw_json: &str) -> (i32, String) {
    let parsed = parse_json(raw_json).ok();
    let pairs = parsed
        .as_ref()
        .and_then(JsonValue::as_object)
        .map(<[(String, JsonValue)]>::to_vec);
    let slug = pairs
        .as_ref()
        .and_then(|p| p.iter().find(|(k, _)| k == "slug"))
        .and_then(|(_, v)| v.as_str())
        .filter(|s| is_valid_slug(s))
        .map(str::to_owned);
    let (Some(mut fields), Some(slug)) = (pairs, slug) else {
        return (
            1,
            String::from(
                "record: stdin is not the pipeline's verdictRecord: a JSON object with its slug",
            ),
        );
    };
    let record_rel = format!("docs/features/{slug}/verdict.json");
    let pending = dirty_paths_except(root, &record_rel);
    let tree = reviewed_tree(root, head, &record_rel);
    let Some(tree) = tree.filter(|_| pending.is_empty()) else {
        let detail = if pending.is_empty() {
            String::from("HEAD cannot be read")
        } else {
            pending.join(", ")
        };
        return (
            1,
            format!(
                "record: commit the change first, so the record names the tree that was reviewed: {detail}"
            ),
        );
    };
    fields.retain(|(k, _)| k != "schema" && k != "tree");
    fields.push((String::from("schema"), JsonValue::U64(VERDICT_SCHEMA)));
    fields.push((String::from("tree"), JsonValue::Str(tree.clone())));
    let dir = root.join("docs/features").join(&slug);
    let _ = fs::create_dir_all(&dir);
    let target = dir.join("verdict.json");
    let rendered = format!(
        "{}\n",
        format_sorted_json_pretty(&JsonValue::Object(fields))
    );
    if let Err(err) = fs::write(&target, rendered) {
        return (1, format!("record: cannot write {record_rel}: {err}"));
    }
    let short = &tree[..tree.len().min(12)];
    (
        0,
        format!("record: {record_rel} certifies tree {short}; commit it alone, last"),
    )
}

#[cfg(test)]
mod tests {
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static PARITY_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = PARITY_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-parity-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output();
        assert!(
            out.is_ok_and(|o| o.status.success()),
            "git failed: {args:?}"
        );
    }

    fn pb_varint(mut n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while n >= 0x80 {
            out.push(((n & 0x7F) as u8) | 0x80);
            n >>= 7;
        }
        out.push((n & 0x7F) as u8);
        out
    }

    fn pb_len_field(num: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = pb_varint((num << 3) | 2);
        out.extend(pb_varint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }

    fn sample_proto_export(service: &str, records: usize) -> Vec<u8> {
        let mut any_val = pb_len_field(1, service.as_bytes());
        any_val.extend(pb_len_field(9, b"ign"));
        let mut kv = pb_len_field(1, b"service.name");
        kv.extend(pb_len_field(2, &any_val));
        kv.extend(pb_len_field(9, b"ign"));
        let mut res = pb_len_field(9, b"ignored");
        res.extend(pb_len_field(1, &kv));
        let mut scope = Vec::new();
        for _ in 0..records {
            scope.extend(pb_len_field(2, b"rec"));
        }
        let mut block = pb_len_field(1, &res);
        block.extend(pb_len_field(2, &scope));
        block.extend(pb_len_field(9, b"extra"));
        // Add varint (wire 0), 64-bit (wire 1), and 32-bit (wire 5) fields to exercise all wire types
        block.extend(pb_varint(3 << 3));
        block.extend(pb_varint(300));
        block.extend(pb_varint((4 << 3) | 1));
        block.extend([0u8; 8]);
        block.extend(pb_varint((5 << 3) | 5));
        block.extend([0u8; 4]);
        let mut top = pb_len_field(1, &block);
        top.extend(pb_len_field(9, b"other"));
        top
    }

    #[test]
    fn proto_and_json_decoders_handle_valid_and_invalid_payloads() {
        let pb = sample_proto_export("billing", 2);
        assert_eq!(
            proto_blocks(&pb),
            Ok(vec![(Some(String::from("billing")), 2)])
        );
        let no_svc = pb_len_field(
            1,
            &pb_len_field(1, &pb_len_field(1, &pb_len_field(1, b"k"))),
        );
        assert_eq!(proto_blocks(&no_svc), Ok(vec![(None, 0)]));
        assert!(proto_blocks(&[0x80]).is_err());
        let long_varint = [
            0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00,
        ];
        assert_eq!(decode_varint(&long_varint, 0), Ok((0, 11)));
        assert!(proto_blocks(&[(1 << 3) | 2, 10, 1]).is_err());
        assert!(proto_blocks(&[(1 << 3) | 3]).is_err());

        let js = br#"{"resourceSpans":[{"resource":{"attributes":[{"key":"env","value":{"stringValue":"dev"}},{"key":"service.name","value":{"stringValue":"api"}}]},"scopeSpans":[{"spans":[{},{}]}]}]}"#;
        assert_eq!(
            json_blocks("traces", js),
            Ok(vec![(Some(String::from("api")), 2)])
        );
        let metrics = br#"{"resourceMetrics":[{"scopeMetrics":[{"metrics":[{}]}]}]}"#;
        assert_eq!(json_blocks("metrics", metrics), Ok(vec![(None, 1)]));
        let logs = br#"{"resourceLogs":[]}"#;
        assert_eq!(json_blocks("logs", logs), Ok(vec![]));
        assert_eq!(json_blocks("logs", b"{}"), Ok(vec![]));
        assert!(json_blocks("traces", &[0xFF]).is_err());
        assert!(json_blocks("traces", b"{bad").is_err());
    }

    #[test]
    fn sink_state_judge_and_http_handler_cover_all_paths() {
        let mut st = SinkState::new();
        assert_eq!(
            st.judge(&[String::from("traces")], "svc"),
            vec!["traces: nothing arrived at the sink"]
        );
        st.blocks
            .entry(String::from("traces"))
            .or_default()
            .push((Some(String::from("svc")), 0));
        assert_eq!(
            st.judge(&[String::from("traces")], "svc"),
            vec!["traces: only empty exports arrived"]
        );
        st.blocks
            .entry(String::from("traces"))
            .or_default()
            .push((Some(String::from("other")), 1));
        let wrong = st.judge(&[String::from("traces")], "svc");
        assert!(wrong[0].contains("expected 'svc'"));

        // Exercise HTTP handler over real loopback TCP
        let bound =
            TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr().map(|a| (l, a)));
        assert!(bound.is_ok_and(|(listener, addr)| {
            let shared = Arc::new(Mutex::new(SinkState::new()));
            let bg = Arc::clone(&shared);
            let srv = thread::spawn(move || {
                for _ in 0..10 {
                    let _ = listener
                        .accept()
                        .map(|(stream, _)| handle_sink_connection(&stream, &bg));
                }
            });
            let send_raw = |raw: &[u8]| -> String {
                let mut resp = String::new();
                let _ = TcpStream::connect(addr).map(|mut s| {
                    let _ = s.write_all(raw);
                    let _ = s.shutdown(std::net::Shutdown::Write);
                    let _ = s.read_to_string(&mut resp);
                });
                resp
            };
            assert_eq!(send_raw(b""), "");
            assert!(
                send_raw(b"GET /v1/traces HTTP/1.1\r\nBadHeaderNoColon\r\nHost: x").contains("405")
            );
            assert!(send_raw(b"GET /v1/traces HTTP/1.1\r\n\r\n").contains("405"));
            assert!(
                send_raw(b"POST /v1/nope HTTP/1.1\r\nContent-Length: 0\r\n\r\n").contains("404")
            );
            assert!(
                send_raw(b"POST /v1/logs HTTP/1.1\r\nContent-Length: 10\r\n\r\nhi").contains("400")
            );
            let pb = sample_proto_export("svc", 1);
            let mut req_pb = format!(
                "POST /v1/traces?x=1 HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                pb.len()
            )
            .into_bytes();
            req_pb.extend_from_slice(&pb);
            assert!(send_raw(&req_pb).contains("200 OK"));
            let body_js = r#"{"resourceMetrics":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"svc"}}]},"scopeMetrics":[{"metrics":[{}]}]}]}"#;
            let chunked = format!(
                "POST /v1/metrics HTTP/1.1\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x};ext=1\r\n{body_js}\r\n0\r\n\r\n",
                body_js.len()
            );
            assert!(send_raw(chunked.as_bytes()).contains("200 OK"));
            assert!(
                send_raw(b"POST /v1/logs HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: 3\r\n\r\nbad")
                    .contains("400")
            );
            assert!(
                send_raw(b"POST /v1/logs HTTP/1.1\r\nContent-Encoding: gzip\r\nContent-Length: 4\r\n\r\nnope")
                    .contains("400")
            );
            let gz_bytes = Command::new("gzip")
                .arg("-c")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .and_then(|mut c| {
                    write_stdin(c.stdin.take(), br#"{"resourceLogs":[]}"#);
                    c.wait_with_output()
                })
                .map(|o| o.stdout)
                .unwrap_or_default();
            write_stdin::<Vec<u8>>(None, b"");
            let mut req_gz = format!(
                "POST /v1/logs HTTP/1.1\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                gz_bytes.len()
            )
            .into_bytes();
            req_gz.extend_from_slice(&gz_bytes);
            assert!(send_raw(&req_gz).contains("200 OK"));
            let _ = srv.join();
            true
        }));

        assert!(read_chunked_body(&mut &b""[..]).is_err());
        assert!(read_chunked_body(&mut &b"zz\r\n"[..]).is_err());
        assert!(read_chunked_body(&mut &b"5\r\nab"[..]).is_err());
    }

    #[test]
    fn run_telemetry_sink_succeeds_and_reports_failures() {
        let dir = temp_dir("sink");
        let empty = run_telemetry_sink(&TelemetrySinkOptions {
            service: String::from("s"),
            require: vec![String::from("traces")],
            wait_secs: 0.0,
            port: 0,
            telemetry_dir: None,
            command: Vec::new(),
            cwd: dir.clone(),
        });
        assert_eq!(empty.exit_code, 2);

        let occupied = TcpListener::bind(("127.0.0.1", 0)).ok();
        let busy_port = occupied
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map_or(0, |a| a.port());
        let bind_err = run_telemetry_sink(&TelemetrySinkOptions {
            service: String::from("s"),
            require: vec![String::from("traces")],
            wait_secs: 0.0,
            port: busy_port,
            telemetry_dir: None,
            command: vec![String::from("true")],
            cwd: dir.clone(),
        });
        assert_eq!(bind_err.exit_code, 1);
        drop(occupied);

        let tdir = dir.join("t");
        let fail = run_telemetry_sink(&TelemetrySinkOptions {
            service: String::from("svc"),
            require: vec![String::from("traces")],
            wait_secs: 0.05,
            port: 0,
            telemetry_dir: Some(tdir.clone()),
            command: vec![String::from("false")],
            cwd: dir.clone(),
        });
        assert_eq!(fail.exit_code, 1);
        assert!(tdir.join("events.jsonl").is_file());

        let missing_bin = run_telemetry_sink(&TelemetrySinkOptions {
            service: String::from("svc"),
            require: vec![String::from("traces")],
            wait_secs: 0.0,
            port: 0,
            telemetry_dir: None,
            command: vec![String::from("__ratchet_no_such_cmd__")],
            cwd: dir.clone(),
        });
        assert_eq!(missing_bin.exit_code, 1);

        let script = r#"python3 -c 'import os, urllib.request; req = urllib.request.Request(os.environ["OTEL_EXPORTER_OTLP_ENDPOINT"] + "/v1/traces", data=b"{\"resourceSpans\":[{\"resource\":{\"attributes\":[{\"key\":\"service.name\",\"value\":{\"stringValue\":\"demo\"}}]},\"scopeSpans\":[{\"spans\":[{}]}]}]}", headers={"Content-Type":"application/json"}); urllib.request.urlopen(req).read()'"#;
        let ok = run_telemetry_sink(&TelemetrySinkOptions {
            service: String::from("demo"),
            require: vec![String::from("traces")],
            wait_secs: 1.0,
            port: 0,
            telemetry_dir: Some(tdir),
            command: vec![String::from("sh"), String::from("-c"), String::from(script)],
            cwd: dir.clone(),
        });
        assert_eq!(ok.exit_code, 0, "sink lines: {:?}", ok.lines);
        assert!(ok.lines[0].contains("arrived for service.name 'demo'"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_time_stamps_duration_and_line_reporting() {
        assert_eq!(format_utc_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(parse_utc_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc_iso("2026-02-05T01:02:03Z"), Some(1_770_253_323));
        assert_eq!(parse_utc_iso("bad"), None);
        assert_eq!(parse_utc_iso("2026-13-01T00:00:00Z"), None);
        assert_eq!(spell_duration(5.0), "5s");
        assert_eq!(spell_duration(65.0), "1m 5s");
        assert_eq!(spell_duration(3_665.0), "1h 1m 5s");

        let dir = temp_dir("runtime");
        assert!(run_time_line(&dir).contains("no start stamp"));
        stamp_run_start(&dir, Some("feat/a"));
        stamp_run_start(&dir, Some("feat/a"));
        assert!(run_time_line(&dir).contains("no end stamp"));
        stamp_run_end(&dir);
        assert!(run_time_line(&dir).contains("no gates for `check`"));

        let _ = fs::write(
            dir.join("justfile"),
            "# comment\ntier0_tree := \"lint\"\ntier0_gates := tier0_tree + tier0_tree + unknown_ref + \" fmt\"\ntier1_gates := 'test'\n\ncheck:\n    echo ok\n",
        );
        assert!(run_time_line(&dir).contains("check did not run"));

        let stamps_json =
            r#"{"branch":"feat/a","start":"2026-01-01T00:00:00Z","end":"2026-01-01T00:10:00Z"}"#;
        let _ = fs::write(dir.join(RUN_TIME_FILE), stamps_json);
        let timing_one = concat!(
            "not-json\n",
            "{\"kind\":\"gate\",\"gates\":[\"lint\"]}\n",
            "{\"kind\":\"tier\",\"gates\":[\"lint\"],\"at\":\"2026-01-01T00:01:00Z\",\"seconds\":1}\n",
            "{\"kind\":\"tier\",\"gates\":[\"lint\",\"fmt\",\"test\"],\"seconds\":1}\n",
            "{\"kind\":\"tier\",\"gates\":[\"lint\",\"fmt\",\"test\"],\"at\":\"2025-01-01T00:00:00Z\",\"seconds\":1}\n",
            "{\"kind\":\"tier\",\"gates\":[\"lint\",\"fmt\",\"test\"],\"at\":\"2026-01-01T00:01:00Z\"}\n",
            "{\"kind\":\"tier\",\"gates\":[\"lint\",\"fmt\",\"test\"],\"at\":\"2026-01-01T00:02:00Z\",\"seconds\":12,\"status\":\"green\",\"tree\":\"aaa\"}\n"
        );
        let _ = fs::write(dir.join(TIMING_FILE), timing_one);
        assert!(run_time_line(&dir).contains("check ran once, 12s"));

        let timing_two_diff = format!(
            "{timing_one}{{\"kind\":\"tier\",\"gates\":[\"lint\",\"fmt\",\"test\"],\"at\":\"2026-01-01T00:03:00Z\",\"seconds\":8,\"status\":\"green\",\"tree\":\"bbb\"}}\n"
        );
        let _ = fs::write(dir.join(TIMING_FILE), &timing_two_diff);
        assert!(run_time_line(&dir).contains("none ran on a tree"));

        let timing_repeat = format!(
            "{timing_two_diff}{{\"kind\":\"tier\",\"gates\":[\"lint\",\"fmt\",\"test\"],\"at\":\"2026-01-01T00:04:00Z\",\"seconds\":5,\"status\":\"green\",\"tree\":\"aaa\"}}\n"
        );
        let _ = fs::write(dir.join(TIMING_FILE), timing_repeat);
        assert!(run_time_line(&dir).contains("1 of them ran on a tree"));

        stamp_run_start(&dir, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn criteria_digest_and_merge_ready_record_work() {
        let dir = temp_dir("crit-rec");
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::write(dir.join("README.md"), "# Demo\n");
        git_ok(&dir, &["add", "-A"]);
        git_ok(&dir, &["commit", "-q", "-m", "init"]);

        let body =
            b"# T\r\n\r\n## Criteria\r\n\r\n- one\r\n   \t\r\n- two\r\n## Other\r\nignored\r\n";
        let extracted = extract_criteria(body, b"## Criteria");
        assert_eq!(
            extracted.as_deref(),
            Some(&b"## Criteria\n- one\n- two\n"[..])
        );
        assert_eq!(extract_criteria(body, b"## Missing"), None);

        assert_eq!(run_criteria_digest("## Criteria", b"", "stdin", &dir).0, 2);
        assert_eq!(run_criteria_digest("## Missing", body, "stdin", &dir).0, 3);
        assert_eq!(
            run_criteria_digest_with_git("## Criteria", body, "stdin", &dir, "__no_such_git__").0,
            2
        );
        assert_eq!(
            run_criteria_digest_with_git("## Criteria", body, "stdin", &dir, "false").0,
            2
        );
        let (code, digest, err) = run_criteria_digest("## Criteria", body, "stdin", &dir);
        assert_eq!((code, err), (0, None));
        assert_eq!(String::from_utf8_lossy(&digest).trim().len(), 40);

        assert!(is_valid_slug("prune-comments"));
        assert!(!is_valid_slug(""));
        assert!(!is_valid_slug("Bad_Slug"));
        assert_eq!(
            format_sorted_json_pretty(&JsonValue::Object(vec![
                (
                    String::from("b"),
                    JsonValue::Array(vec![JsonValue::U64(1), JsonValue::U64(2)])
                ),
                (String::from("a"), JsonValue::Array(vec![])),
                (String::from("c"), JsonValue::Object(vec![])),
            ])),
            "{\n  \"a\": [],\n  \"b\": [\n    1,\n    2\n  ],\n  \"c\": {}\n}"
        );

        let (bad_code, bad_msg) = record_merge_verdict(&dir, "HEAD", "not json");
        assert_eq!(bad_code, 1);
        assert!(bad_msg.contains("not the pipeline's verdictRecord"));

        let payload =
            r#"{"slug":"prune-comments","verdict":"approve","unresolved":[],"openQuestions":[]}"#;
        let _ = fs::write(dir.join("dirty.txt"), "x\n");
        let (dirty_code, dirty_msg) = record_merge_verdict(&dir, "HEAD", payload);
        assert_eq!(dirty_code, 1);
        assert!(dirty_msg.contains("dirty.txt"));
        let _ = fs::remove_file(dir.join("dirty.txt"));

        let (bad_head, bad_head_msg) = record_merge_verdict(&dir, "no-such-ref", payload);
        assert_eq!(bad_head, 1);
        assert!(bad_head_msg.contains("HEAD cannot be read"));

        let (ok_code, ok_msg) = record_merge_verdict(&dir, "HEAD", payload);
        assert_eq!(ok_code, 0, "{ok_msg}");
        assert!(ok_msg.contains("docs/features/prune-comments/verdict.json certifies tree"));
        let (ok_code2, _) = record_merge_verdict(&dir, "HEAD", payload);
        assert_eq!(ok_code2, 0);
        let written = fs::read_to_string(dir.join("docs/features/prune-comments/verdict.json"))
            .unwrap_or_default();
        assert!(written.starts_with(
            "{\n  \"openQuestions\": [],\n  \"schema\": 1,\n  \"slug\": \"prune-comments\",\n"
        ));
        assert!(written.ends_with("}\n"));

        // Write failure path when target verdict.json is a directory
        let _ = fs::remove_file(dir.join("docs/features/prune-comments/verdict.json"));
        let _ = fs::create_dir_all(dir.join("docs/features/prune-comments/verdict.json"));
        let (werr_code, werr_msg) = record_merge_verdict(&dir, "HEAD", payload);
        assert_eq!(werr_code, 1);
        assert!(werr_msg.contains("cannot write"));

        let _ = fs::remove_dir_all(&dir);
    }
}
