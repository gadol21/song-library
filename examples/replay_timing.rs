//! Fetch a word-timing telemetry attempt from Axiom (or a local JSON file) and replay its raw ElevenLabs Scribe
//! and Forced Alignment responses offline against the current `word_timing` and `scribe` code.
//!
//! Usage:
//!   AXIOM_QUERY_TOKEN=xaat-... cargo run --example replay_timing -- <attempt_id> [--save-fixture out.json]
//!   cargo run --example replay_timing -- --file event.json [--save-fixture out.json]

use std::path::PathBuf;

use serde_json::{json, Value};

use singalong::{config, scribe, telemetry, word_timing};

fn usage() -> ! {
    eprintln!(
        "Usage:\n  cargo run --example replay_timing -- <attempt_id> [--save-fixture out.json]\n  cargo run --example replay_timing -- --file <event.json> [--save-fixture out.json]"
    );
    std::process::exit(2);
}

fn youtube_jump_url(base_url: &str, seconds: f64) -> String {
    let t = seconds.max(0.0).floor() as u64;
    if base_url.contains('?') {
        format!("{}&t={}", base_url, t)
    } else {
        format!("{}?t={}", base_url, t)
    }
}

async fn fetch_from_axiom(
    attempt_id: &str,
    dataset: &str,
    token: &str,
    base_url: &str,
) -> Result<Vec<Value>, String> {
    let safe_id = attempt_id.replace('"', "");
    let apl = format!(
        "['{}'] | where attempt_id == \"{}\" | sort by _time asc",
        dataset, safe_id
    );
    let trimmed = base_url.trim_end_matches('/');
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let query_url = if after_scheme.eq_ignore_ascii_case("api.axiom.co") {
        format!("{}/v1/datasets/_apl?format=legacy", trimmed)
    } else {
        format!("{}/v1/query/_apl?format=legacy", trimmed)
    };
    let client = reqwest::Client::new();
    let resp = client
        .post(query_url)
        .header("Authorization", format!("Bearer {}", token))
        .header("Content-Type", "application/json")
        .body(json!({ "apl": apl }).to_string())
        .send()
        .await
        .map_err(|e| format!("Axiom request failed: {}", e))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("Axiom HTTP {}: {}", status, text));
    }
    let body: Value = serde_json::from_str(&text).map_err(|e| format!("Invalid JSON: {}", e))?;
    let matches = body
        .get("matches")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("Unexpected Axiom response shape: {}", text))?;
    Ok(matches
        .iter()
        .filter_map(|m| m.get("data").cloned())
        .collect())
}

fn replay_attempt(event: &Value, related: &[Value], save_fixture: Option<&PathBuf>) {
    let str_of = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or("-");
    println!("============================================================");
    println!("Attempt:   {}", str_of("attempt_id"));
    println!("Time:      {}", str_of("_time"));
    println!(
        "Build:     v{} ({}, {} / {})",
        str_of("app_version"),
        str_of("git_sha"),
        str_of("os"),
        str_of("run_mode")
    );
    println!("Song:      {} — {}", str_of("title"), str_of("artist"));
    println!(
        "Mode:      {} | audio_mode={} | status={}",
        str_of("mode"),
        str_of("audio_mode"),
        str_of("status")
    );
    if let Some(url) = event.get("singer_youtube_url").and_then(Value::as_str) {
        println!("Singer YT: {}", url);
    }
    if let Some(url) = event.get("karaoke_youtube_url").and_then(Value::as_str) {
        println!("Karaoke YT: {}", url);
    }
    if let Some(err) = event.get("error_message").and_then(Value::as_str) {
        println!("Error [{}]: {}", str_of("error_stage"), err);
    }
    let shift = event
        .get("offset_seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    println!(
        "Sync:      offset={:+.3}s agreement={:?}",
        shift,
        event.get("sync_agreement").and_then(Value::as_f64)
    );
    println!(
        "Prod:      source={} fa_accepted={:?} fa_level={} fa_reason={} unfitted_verses={:?} untimed_verses={:?}",
        str_of("timing_source"),
        event.get("fa_accepted").and_then(Value::as_bool),
        str_of("fa_level"),
        str_of("fa_reason"),
        event.get("unfitted_verse_count").and_then(Value::as_u64),
        event.get("untimed_verse_count").and_then(Value::as_u64),
    );

    let lyrics_text = telemetry::decode_string_field(event, "lyrics_text", "lyrics_text_gz_b64")
        .unwrap_or_default();
    let verses: Vec<String> = lyrics_text
        .split("\n\n")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .collect();
    let scribe_raw = telemetry::decode_payload_field(event, "scribe_raw_json", "scribe_raw_gz_b64");
    let fa_raw = telemetry::decode_payload_field(event, "fa_raw_json", "fa_raw_gz_b64");

    if let Some(path) = save_fixture {
        let fixture = json!({
            "attempt_id": event.get("attempt_id"),
            "title": event.get("title"),
            "artist": event.get("artist"),
            "singer_youtube_url": event.get("singer_youtube_url"),
            "karaoke_youtube_url": event.get("karaoke_youtube_url"),
            "offset_seconds": shift,
            "verses": verses,
            "scribe_raw": scribe_raw,
            "fa_raw": fa_raw,
        });
        if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(&fixture).unwrap()) {
            eprintln!("Failed to write fixture {}: {}", path.display(), e);
        } else {
            println!("Saved fixture to {}", path.display());
        }
    }

    println!("------------------------------------------------------------");
    let Some(sc_raw) = scribe_raw.as_ref() else {
        println!("No raw Scribe response stored on this attempt (cannot replay locally).");
        return;
    };
    let sc = match scribe::parse_response(sc_raw) {
        Ok(t) => t,
        Err(e) => {
            println!("Failed to parse Scribe response: {}", e.message);
            return;
        }
    };
    let is_full = event.get("mode").and_then(Value::as_str) != Some("window");
    match word_timing::time_words(&verses, &sc.words, shift, is_full) {
        Ok(sc_timed) => {
            let untimed = sc_timed
                .timings
                .iter()
                .filter(|t| t.get("start_time").is_none_or(Value::is_null))
                .count();
            println!(
                "Local Scribe replay: {} verses ({} untimed, {} suggested repeats, {} warnings)",
                sc_timed.timings.len(),
                untimed,
                sc_timed.suggested_repeats.len(),
                sc_timed.warnings.len()
            );
            for w in &sc_timed.warnings {
                println!("  [scribe warn] {}", w);
            }
        }
        Err(e) => println!("Local Scribe replay failed: {}", e),
    }

    if let Some(fa_val) = fa_raw.as_ref() {
        match scribe::parse_forced_alignment(fa_val) {
            Ok(fa) => {
                let check = word_timing::evaluate_forced_alignment_with_losses(
                    &verses, &fa.words, &sc.words,
                );
                let health = word_timing::diagnose_forced_alignment(&verses, &fa);
                println!(
                    "Local FA replay:     accepted={} level={} reason={} properly_timed={}/{} anchors={}/{} loss={:.3}",
                    check.accepted,
                    check.level,
                    check.reason,
                    check.properly_timed,
                    check.total_words,
                    check.agreeing_anchors,
                    check.shared_anchors,
                    fa.loss
                );
                println!(
                    "Local FA health:     mismatch={} overall_loss={:.3} properly_timed={}/{} flagged_verses={:?}",
                    health.mismatch_detected,
                    health.overall_loss,
                    health.properly_timed,
                    health.total_words,
                    health.flagged_verses
                );
                let singer_yt = event.get("singer_youtube_url").and_then(Value::as_str);
                for v in &check.verses {
                    if v.status == "good" {
                        continue;
                    }
                    let first_t = v
                        .lines
                        .iter()
                        .flatten()
                        .find_map(|w| w.fa_start.or(w.scribe_start));
                    let jump = match (singer_yt, first_t) {
                        (Some(url), Some(t)) => format!("  {}", youtube_jump_url(url, t)),
                        _ => String::new(),
                    };
                    println!(
                        "  Verse {:>2}: status={:<8} reason={:<22} timed={}/{} anchors={}/{}{}",
                        v.verse + 1,
                        v.status,
                        v.reason,
                        v.properly_timed,
                        v.total_words,
                        v.agreeing_anchors,
                        v.shared_anchors,
                        jump
                    );
                }
            }
            Err(e) => println!("Failed to parse Forced Alignment response: {}", e.message),
        }
    }

    if !related.is_empty() {
        println!("------------------------------------------------------------");
        println!("Follow-up events ({}):", related.len());
        for rel in related {
            let kind = rel.get("event_type").and_then(Value::as_str).unwrap_or("?");
            let ts = rel.get("_time").and_then(Value::as_str).unwrap_or("?");
            match kind {
                "lyrics_audit" => {
                    println!(
                        "  {} [lyrics_audit] match={} changes={:?} summary={}",
                        ts,
                        rel.get("audit_overall_match")
                            .and_then(Value::as_str)
                            .unwrap_or("-"),
                        rel.get("audit_changes_count").and_then(Value::as_u64),
                        rel.get("audit_summary_he")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    );
                }
                "timing_feedback" => {
                    println!(
                        "  {} [timing_feedback] kind={} detail={}",
                        ts,
                        rel.get("feedback_kind")
                            .and_then(Value::as_str)
                            .unwrap_or("-"),
                        rel.get("feedback_detail_json")
                            .and_then(Value::as_str)
                            .unwrap_or("{}")
                    );
                }
                _ => println!("  {} [{}]", ts, kind),
            }
        }
    }
    println!("============================================================");
}

#[tokio::main]
async fn main() {
    config::init(config::default_home(false));
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let mut file_path: Option<PathBuf> = None;
    let mut save_fixture: Option<PathBuf> = None;
    let mut attempt_id: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file" => {
                i += 1;
                file_path = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--save-fixture" => {
                i += 1;
                save_fixture = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--help" | "-h" => usage(),
            other if !other.starts_with('-') && attempt_id.is_none() => {
                attempt_id = Some(other.to_string());
            }
            _ => usage(),
        }
        i += 1;
    }

    if let Some(path) = file_path {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            eprintln!("Cannot read {}: {}", path.display(), e);
            std::process::exit(1);
        });
        let val: Value = serde_json::from_str(&text).unwrap_or_else(|e| {
            eprintln!("Invalid JSON in {}: {}", path.display(), e);
            std::process::exit(1);
        });
        let event = val.get("data").unwrap_or(&val);
        replay_attempt(event, &[], save_fixture.as_ref());
        return;
    }

    let id = attempt_id.unwrap_or_else(|| usage());
    let token = std::env::var("AXIOM_QUERY_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            eprintln!("Set AXIOM_QUERY_TOKEN in your environment or .env to query Axiom.");
            std::process::exit(1);
        });
    let dataset = std::env::var("SINGALONG_AXIOM_DATASET")
        .or_else(|_| std::env::var("AXIOM_DATASET"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "singalong-timing".into());
    let base_url = std::env::var("SINGALONG_TELEMETRY_URL")
        .or_else(|_| std::env::var("SINGALONG_AXIOM_URL"))
        .or_else(|_| std::env::var("AXIOM_EDGE_URL"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://eu-central-1.aws.edge.axiom.co".into());

    let events = fetch_from_axiom(&id, &dataset, token.trim(), &base_url)
        .await
        .unwrap_or_else(|e| {
            eprintln!("{}", e);
            std::process::exit(1);
        });
    let Some(attempt) = events
        .iter()
        .find(|e| e.get("event_type").and_then(Value::as_str) == Some("timing_attempt"))
    else {
        eprintln!("No timing_attempt event found for attempt_id={}", id);
        std::process::exit(1);
    };
    let related: Vec<Value> = events
        .iter()
        .filter(|e| e.get("event_type").and_then(Value::as_str) != Some("timing_attempt"))
        .cloned()
        .collect();
    replay_attempt(attempt, &related, save_fixture.as_ref());
}
