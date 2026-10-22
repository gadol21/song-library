//! Golden test: what the exporters and the storage produce for the fixture songs in tests/fixtures.
//!
//! The expected output in tests/golden was made by the version of the code that kept songs as loose JSON objects, so a
//! change to how songs are represented must not change any of it. After a change on purpose, run with
//! UPDATE_GOLDEN=1 and look at the diff of tests/golden.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;
use singalong::{config, pptx, storage, theme::Theme};

fn fixtures() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            let value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
            (name, value)
        })
        .collect()
}

/// JSON with sorted keys and numbers written the same whether they were stored as 3 or 3.0
fn canon(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let items: Vec<String> = keys
                .iter()
                .map(|k| format!("{:?}:{}", k, canon(&m[*k])))
                .collect();
            format!("{{{}}}", items.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canon).collect::<Vec<_>>().join(",")),
        Value::Number(n) => {
            let f = n.as_f64().unwrap();
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", f as i64)
            } else {
                format!("{}", f)
            }
        }
        other => other.to_string(),
    }
}

/// A song as stored or sent, without what changes from run to run
fn shown(song: &impl serde::Serialize, home: &Path) -> String {
    let mut v = serde_json::to_value(song).unwrap();
    if let Value::Object(m) = &mut v {
        m.remove("updated_at");
        m.remove("created_at");
    }
    canon(&v).replace(&home.to_string_lossy().into_owned(), "$HOME")
}

/// GOLDEN_FULL=1 keeps every part of a deck in full (to find what differs); the checked-in files hold a checksum per part
fn full() -> bool {
    std::env::var_os("GOLDEN_FULL").is_some()
}

fn check(name: &str, actual: &str) {
    let dir = if full() {
        "tests/golden-full"
    } else {
        "tests/golden"
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir).join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{} is missing: run with UPDATE_GOLDEN=1", path.display()));
    assert!(
        expected == actual,
        "{} differs from what is produced now (run with UPDATE_GOLDEN=1 to see the diff)",
        name
    );
}

fn wav(seconds: usize) -> Vec<u8> {
    let rate = 8000usize;
    let n = seconds * rate;
    let mut b = Vec::new();
    b.extend(b"RIFF");
    b.extend(((36 + n * 2) as u32).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend((rate as u32).to_le_bytes());
    b.extend((rate as u32 * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(((n * 2) as u32).to_le_bytes());
    for i in 0..n {
        b.extend((((i as f64 / 20.0).sin() * 3000.0) as i16).to_le_bytes());
    }
    b
}

/// The parts of a .pptx: XML and relationship parts in full when GOLDEN_FULL is set, else by size and checksum
fn pptx_parts(path: &Path) -> String {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut names: Vec<String> = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().name().to_string())
        .collect();
    names.sort();
    let mut out = String::new();
    for name in names {
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name(&name).unwrap(), &mut data).unwrap();
        if full() && (name.ends_with(".xml") || name.ends_with(".rels")) {
            writeln!(out, "=== {}\n{}", name, String::from_utf8_lossy(&data)).unwrap();
        } else if name.ends_with(".png") {
            // Backgrounds are drawn with floating point math that may differ by a bit between machines: only that it is there
            writeln!(out, "=== {} (a picture)", name).unwrap();
        } else {
            let sum: u64 = data.iter().fold(1469598103934665603u64, |h, b| {
                (h ^ *b as u64).wrapping_mul(1099511628211)
            });
            writeln!(out, "=== {} ({} bytes, {:016x})", name, data.len(), sum).unwrap();
        }
    }
    out
}

#[test]
fn exporters_and_storage_keep_their_output() {
    let home = tempfile::tempdir().unwrap();
    let home_path = home.path().canonicalize().unwrap();
    config::init(home_path.clone());
    config::ensure_dirs();
    let audio_file = home_path.join("fixture.wav");
    std::fs::write(&audio_file, wav(3)).unwrap();

    for (name, fixture) in fixtures() {
        let song = song_from(&fixture);
        let light_on_dark = Theme::default();
        let dark_on_light = Theme {
            text_color: "#222222".into(),
            bg_color: "#EEEEEE".into(),
            ..Theme::default()
        };
        let themes = [light_on_dark.for_song(&song), dark_on_light.for_song(&song)];
        let mut report = String::new();
        for (i, theme) in themes.iter().enumerate() {
            for duration in [0.0, 30.0] {
                writeln!(report, "--- ass theme {} duration {}", i, duration).unwrap();
                report.push_str(&ass(&song, duration, theme));
                report.push('\n');
            }
        }
        check(&format!("{}/ass.txt", name), &report);

        let mut report = String::new();
        for length in [0.0, 5.0, 40.0] {
            writeln!(report, "plan {}: {}", length, plan(&song, length)).unwrap();
        }
        writeln!(report, "sizes: {}", sizes(&song)).unwrap();
        check(&format!("{}/plan.txt", name), &report);

        for (wait, anim, audio) in [
            (true, true, false),
            (false, false, false),
            (true, true, true),
            (false, true, true),
        ] {
            let mut with_audio = song_from(&fixture);
            if audio {
                set_audio_path(&mut with_audio, &audio_file);
            }
            let path = pptx::generate_presentation(
                std::slice::from_ref(&with_audio),
                "Perf <T>",
                "golden",
                None,
                wait,
                anim,
            )
            .unwrap();
            let label = format!("wait{}-anim{}-audio{}", wait as u8, anim as u8, audio as u8);
            check(&format!("{}/pptx-{}.txt", name, label), &pptx_parts(&path));
            std::fs::remove_file(path).unwrap();
        }
    }

    storage_story(&home_path);
}

/// Saves, reads, tempo changes and performances, with what each step answered
fn storage_story(home: &Path) {
    let mut out = String::new();
    let fixtures = fixtures();
    let fixture = |name: &str| fixtures.iter().find(|(n, _)| n == name).unwrap().1.clone();
    let audio = wav(2);

    let saved = save(song_from(&fixture("plain")), Some((&audio, ".wav")), None);
    writeln!(out, "saved plain with audio: {}", shown(&saved, home)).unwrap();
    writeln!(out, "get plain: {}", shown(&get("plain").unwrap(), home)).unwrap();
    writeln!(
        out,
        "lrc: {}",
        std::fs::read_to_string(storage::lrc_path("plain")).unwrap()
    )
    .unwrap();

    writeln!(
        out,
        "set_bpm 101.23: {}",
        storage::set_bpm("plain", Some(101.23)).unwrap()
    )
    .unwrap();
    writeln!(
        out,
        "if absent 5: {}",
        storage::set_bpm_if_absent("plain", Some(5.0)).unwrap()
    )
    .unwrap();
    writeln!(out, "bpm now: {}", shown(&get("plain").unwrap(), home)).unwrap();
    writeln!(
        out,
        "set_bpm none: {}",
        storage::set_bpm("plain", None).unwrap()
    )
    .unwrap();
    writeln!(out, "bpm null: {}", shown(&get("plain").unwrap(), home)).unwrap();
    writeln!(
        out,
        "set_bpm nobody: {}",
        storage::set_bpm("nobody", Some(100.0)).unwrap()
    )
    .unwrap();

    // saved again without audio: the tempo (here: none found) stays; with new audio it is dropped
    let again = save(song_from(&fixture("plain")), None, None);
    writeln!(out, "resaved without audio: {}", shown(&again, home)).unwrap();
    let again = save(song_from(&fixture("plain")), Some((&audio, ".wav")), None);
    writeln!(out, "resaved with audio: {}", shown(&again, home)).unwrap();
    storage::set_bpm("plain", Some(88.0)).unwrap();
    let mut with_bpm = fixture("plain");
    with_bpm["bpm"] = serde_json::json!("fast");
    writeln!(
        out,
        "bpm sent as text: {}",
        shown(&save(song_from(&with_bpm), None, None), home)
    )
    .unwrap();
    let mut with_bpm = fixture("plain");
    with_bpm["bpm"] = serde_json::json!(140);
    writeln!(
        out,
        "bpm sent as number: {}",
        shown(&save(song_from(&with_bpm), None, None), home)
    )
    .unwrap();

    // titles without an id, and nothing but verses
    for name in [
        "words",
        "japanese",
        "unsorted",
        "stringy",
        "sparse",
        "lines-mismatch",
        "ai-theme",
    ] {
        let saved = save(song_from(&fixture(name)), None, None);
        writeln!(out, "saved {}: {}", name, shown(&saved, home)).unwrap();
        writeln!(
            out,
            "reloaded {}: {}",
            name,
            shown(&get(&id_of(&saved)).unwrap(), home)
        )
        .unwrap();
    }
    let lrc_dir = std::fs::read_dir(home.join("data/songs")).unwrap().count();
    writeln!(out, "song folders: {}", lrc_dir).unwrap();

    // a stored video turned into a song
    let folder = home.join("data/songs/clip");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("video.mp4"), b"not a real video").unwrap();
    let converted = save(
        song_from(
            &serde_json::json!({"id": "clip", "title": "Clip", "source": "video", "convert_from_video": true, "verses": [{"start_time": 1, "text": "x"}]}),
        ),
        None,
        None,
    );
    writeln!(out, "converted: {}", shown(&converted, home)).unwrap();
    writeln!(out, "video left: {}", folder.join("video.mp4").exists()).unwrap();
    let kept = save(
        song_from(
            &serde_json::json!({"id": "clip2", "title": "Clip Two", "source": "video", "duration": 5, "verses": []}),
        ),
        None,
        None,
    );
    writeln!(
        out,
        "video song saved: {} lrc: {}",
        shown(&kept, home),
        storage::lrc_path("clip2").exists()
    )
    .unwrap();

    let listed = list("");
    writeln!(
        out,
        "list: {}",
        listed
            .iter()
            .map(|s| shown(s, home))
            .collect::<Vec<_>>()
            .join("\n")
    )
    .unwrap();
    writeln!(out, "search 'plain': {}", list("plain").len()).unwrap();
    writeln!(out, "search 'TESTER': {}", list("TESTER").len()).unwrap();
    writeln!(
        out,
        "delete: {} again: {}",
        storage::delete_song("clip2"),
        storage::delete_song("clip2")
    )
    .unwrap();

    let perf = storage::save_performance(
        serde_json::json!({"title": "Show", "date": "2026-01-02", "song_ids": ["plain", "words", "gone"], "bg_color": "#112233"})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap();
    let perf_json = Value::Object(perf);
    writeln!(out, "performance: {}", canon_perf(&perf_json, home)).unwrap();
    let twice = storage::save_performance(
        serde_json::json!({"title": "Show", "song_ids": []})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap();
    writeln!(out, "second with same title: {}", twice["id"]).unwrap();
    writeln!(out, "songs of the first: {}", perf_songs(&perf_json, home)).unwrap();
    writeln!(
        out,
        "delete performance: {}",
        storage::delete_performance("show")
    )
    .unwrap();
    check("storage.txt", &out);
}

fn canon_perf(v: &Value, home: &Path) -> String {
    let mut v = v.clone();
    strip_times(&mut v);
    canon(&v).replace(&home.to_string_lossy().into_owned(), "$HOME")
}

fn strip_times(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("updated_at");
            m.remove("created_at");
            m.values_mut().for_each(strip_times);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_times),
        _ => {}
    }
}

// ---- the parts that depend on how a song is represented (written once for the loose-JSON version)

type Song = singalong::py::Dict;

fn song_from(v: &Value) -> Song {
    v.as_object().unwrap().clone()
}

fn id_of(song: &Song) -> String {
    song["id"].as_str().unwrap().to_string()
}

fn set_audio_path(song: &mut Song, path: &Path) {
    song.insert("audio_path".into(), path.to_string_lossy().into());
}

fn save(song: Song, audio: Option<(&[u8], &str)>, singer: Option<(&[u8], &str)>) -> Song {
    storage::save_song(song, audio, singer).unwrap()
}

fn get(id: &str) -> Option<Song> {
    storage::get_song(id)
}

fn list(search: &str) -> Vec<Song> {
    storage::list_songs(Some(search))
}

fn ass(song: &Song, duration: f64, theme: &Theme) -> String {
    singalong::video::generate_ass_subtitles(song, duration, theme)
}

fn plan(song: &Song, length: f64) -> String {
    match pptx::slide_durations(song, length) {
        None => "none".into(),
        Some(p) => format!(
            "title {:?} verses {:?} audio_on_title {} appears {:?}",
            p.title, p.verses, p.audio_on_title, p.verse_appears
        ),
    }
}

fn sizes(song: &Song) -> String {
    let s = pptx::song_font_sizes(song);
    format!(
        "title {:?} header {:?} verse {:?}",
        s.title, s.header, s.verse
    )
}

fn perf_songs(perf: &Value, home: &Path) -> String {
    let songs = storage::performance_songs(perf.as_object().unwrap());
    songs
        .iter()
        .map(|s| shown(s, home))
        .collect::<Vec<_>>()
        .join("\n")
}
