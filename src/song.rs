//! A song as it is stored in song.json and exchanged with the page.
//!
//! Every field the app reads or writes is typed below. Unknown fields are kept in `extra` and written back untouched for
//! backwards/forward compatibility (e.g. legacy `tags` or fields written by a newer version). Named fields are read
//! leniently (a value of the wrong type counts as missing, numbers may be written as text), because a library must open
//! whatever an older version or the page wrote.

use std::path::PathBuf;

use serde::de::{DeserializeOwned, Deserializer};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::py;

/// What is known about a song's tempo. It is detected once, in the background (see `bpm`), so the song first has no
/// answer at all, and then either a tempo or the fact that none was found. The three differ in `song.json`: the key is
/// missing, `null`, or a number.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Bpm {
    /// Not looked at yet: no `bpm` key
    #[default]
    NotDetected,
    /// Looked at and none found, or removed by the user: `"bpm": null`
    NoneFound,
    Value(f64),
}

impl Bpm {
    /// The tempo as stored after a detection or a correction: `None` means "none found".
    pub fn known(tempo: Option<f64>) -> Bpm {
        tempo.map_or(Bpm::NoneFound, |b| Bpm::Value(py::round_to(b, 1)))
    }

    pub fn is_not_detected(&self) -> bool {
        *self == Bpm::NotDetected
    }

    pub fn value(&self) -> Option<f64> {
        match self {
            Bpm::Value(b) => Some(*b),
            _ => None,
        }
    }
}

impl Serialize for Bpm {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Bpm::Value(b) => s.serialize_f64(*b),
            _ => s.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for Bpm {
    /// `null` is a song with no tempo, a number its tempo; anything else (text, a list) is taken as not detected yet, so
    /// the tempo is looked for again.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Bpm, D::Error> {
        Ok(match Value::deserialize(d)? {
            Value::Null => Bpm::NoneFound,
            Value::Number(n) => n.as_f64().map_or(Bpm::NotDetected, Bpm::Value),
            _ => Bpm::NotDetected,
        })
    }
}

/// Readers for values that may have any type; a wrong type is "missing", as `Value::as_str` and friends made it.
mod lenient {
    use super::*;

    pub fn string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        Ok(match Value::deserialize(d)? {
            Value::String(s) => Some(s),
            _ => None,
        })
    }

    pub fn boolean<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
        Ok(Value::deserialize(d)?.as_bool())
    }

    /// Python's `float(value)`: numbers, booleans and numeric text
    pub fn float<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
        Ok(py::float(&Value::deserialize(d)?))
    }

    /// Integer read leniently (number or numeric text); ignores booleans and non-numeric values
    pub fn integer<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
        Ok(match Value::deserialize(d)? {
            Value::Number(n) => n.as_i64().map(|v| v as i32).or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.round() as i32)
            }),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .map(|f| f.round() as i32),
            _ => None,
        })
    }

    /// The id is text; a number is its digits, and a missing, empty or zero id is no id
    pub fn id<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        Ok(match Value::deserialize(d)? {
            Value::String(s) => s,
            v @ Value::Number(_) if py::truthy(Some(&v)) => v.to_string(),
            _ => String::new(),
        })
    }

    /// Deserialize a typed object leniently; null or wrong types count as missing.
    pub fn object_or_none<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: DeserializeOwned,
    {
        Ok(match Value::deserialize(d)? {
            Value::Null => None,
            v @ Value::Object(_) => serde_json::from_value(v).ok(),
            _ => None,
        })
    }

    /// A list whose items that are not what they should be count as empty items; anything but a list is no list
    pub fn list<'de, D, T>(d: D) -> Result<Option<Vec<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: DeserializeOwned + Default,
    {
        Ok(match Value::deserialize(d)? {
            Value::Array(items) => Some(
                items
                    .into_iter()
                    .map(|v| serde_json::from_value(v).unwrap_or_default())
                    .collect(),
            ),
            _ => None,
        })
    }

    pub fn verses<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Verse>, D::Error> {
        Ok(list(d)?.unwrap_or_default())
    }

    pub fn hidot<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Hida>, D::Error> {
        Ok(list(d)?.unwrap_or_default())
    }
}

/// An audience question ("hida") attached to a song: a question slide and an answer slide, with a difficulty level
/// ("easy" or "hard") and optional images stored inside the song's folder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hida {
    #[serde(
        default,
        deserialize_with = "lenient::id",
        skip_serializing_if = "String::is_empty"
    )]
    pub id: String,
    /// "easy" (default) or "hard"
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub difficulty: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub question: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub answer: Option<String>,
    /// Filename inside the song's folder (e.g. "hida-1-q.png")
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub question_image: Option<String>,
    /// Separate filename for the answer slide (e.g. "hida-1-a.png")
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub answer_image: Option<String>,
    /// "reuse" (default: reuse question_image on answer), "custom" (use answer_image), or "none" (no image on answer)
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub answer_image_mode: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Hida {
    pub fn is_hard(&self) -> bool {
        self.difficulty.as_deref() == Some("hard")
    }

    pub fn difficulty_str(&self) -> &'static str {
        if self.is_hard() {
            "hard"
        } else {
            "easy"
        }
    }

    pub fn question_text(&self) -> &str {
        self.question.as_deref().unwrap_or("").trim()
    }

    pub fn answer_text(&self) -> &str {
        self.answer.as_deref().unwrap_or("").trim()
    }

    /// Image filename to show on the answer slide: respects `answer_image_mode` ("none", "custom", or default "reuse").
    pub fn effective_answer_image(&self) -> Option<&str> {
        match self.answer_image_mode.as_deref() {
            Some("none") => None,
            Some("custom") => self
                .answer_image
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| self.question_image.as_deref().filter(|s| !s.is_empty())),
            _ => self
                .answer_image
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| self.question_image.as_deref().filter(|s| !s.is_empty())),
        }
    }
}

/// One word of a verse with word timing: when it starts and when it ends being sung.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Word {
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_time: Option<f64>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_time: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One line of a verse with word timing (`words` is empty or missing when only the line is timed).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Line {
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_time: Option<f64>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_time: Option<f64>,
    #[serde(
        default,
        deserialize_with = "lenient::list",
        skip_serializing_if = "Option::is_none"
    )]
    pub words: Option<Vec<Word>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A verse: its text and when it is sung. A verse without a `start_time` is not timed yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Verse {
    /// The page numbers its verses; the server never reads it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_time: Option<f64>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_time: Option<f64>,
    /// The verse's lines with their words' times (automatic word timing)
    #[serde(
        default,
        deserialize_with = "lenient::list",
        skip_serializing_if = "Option::is_none"
    )]
    pub lines: Option<Vec<Line>>,
    /// Optional alignment-only text with bracketed `[absorbed]` tokens sent to Forced Alignment without changing display lyrics
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub alignment_text: Option<String>,
    /// Optional timing mode: `None`/`"word"` (default) or `"line_sweep"` for concise repeating vocalizations (e.g. "לה לה לה...")
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub timing_mode: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Verse {
    /// A verse from JSON, as lenient as a song's
    pub fn from_value(value: Value) -> Verse {
        serde_json::from_value(value).unwrap_or_default()
    }

    pub fn text(&self) -> &str {
        self.text.as_deref().unwrap_or("")
    }

    /// The first `from` seconds of the audio were cut off and `length` seconds are left: moves the verse's times (and its
    /// lines' and words') that much earlier. A verse that lies wholly outside what is left becomes untimed.
    pub fn shift_times(&mut self, from: f64, length: f64) {
        let Some(start) = self.start_time else {
            return;
        };
        let ended_before = self.end_time.map_or(start < from, |end| end <= from);
        if ended_before || start - from >= length {
            self.start_time = None;
            self.end_time = None;
            self.lines = None;
            return;
        }
        let shift = |t: &mut Option<f64>| {
            if let Some(v) = t {
                *v = (*v - from).clamp(0.0, length);
            }
        };
        shift(&mut self.start_time);
        shift(&mut self.end_time);
        for line in self.lines.iter_mut().flatten() {
            shift(&mut line.start_time);
            shift(&mut line.end_time);
            for word in line.words.iter_mut().flatten() {
                shift(&mut word.start_time);
                shift(&mut word.end_time);
            }
        }
    }

    /// The text's lines as shown on a slide: trimmed, without the empty ones
    pub fn text_lines(&self) -> Vec<String> {
        py::strip(self.text())
            .split('\n')
            .map(py::strip)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()
    }

    /// Untimed verses (no `start_time`) are not shown in a video or timed in a deck.
    pub fn is_timed(&self) -> bool {
        self.start_time.is_some()
    }

    /// The start, 0 when the verse is not timed
    pub fn start(&self) -> f64 {
        self.start_time.unwrap_or(0.0)
    }

    /// The end when the verse has one that means something (a missing or zero `end_time` is "until the next verse")
    pub fn end(&self) -> Option<f64> {
        self.end_time.filter(|e| *e != 0.0)
    }
}

/// One section of a song's piecewise-constant karaoke pitch profile (from `start_time` until the next segment or end).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PitchSegment {
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub start_time: Option<f64>,
    #[serde(
        default,
        deserialize_with = "lenient::integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub semitones: Option<i32>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A song. Unknown fields are kept in `extra` for backwards/forward compatibility and written back untouched.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Song {
    #[serde(
        default,
        deserialize_with = "lenient::id",
        skip_serializing_if = "String::is_empty"
    )]
    pub id: String,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub artist: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub duration: Option<f64>,
    #[serde(default, deserialize_with = "lenient::verses")]
    pub verses: Vec<Verse>,
    #[serde(
        default,
        deserialize_with = "lenient::hidot",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub hidot: Vec<Hida>,
    #[serde(default, skip_serializing_if = "Bpm::is_not_detected")]
    pub bpm: Bpm,
    /// "video" for a karaoke video imported as it is
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub source: Option<String>,
    /// Transient flag sent by the studio when converting an imported karaoke video into a regular song; never persisted.
    #[serde(default, deserialize_with = "lenient::boolean", skip_serializing)]
    pub convert_from_video: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub youtube_url: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub singer_youtube_url: Option<String>,
    /// How the song's audio tracks are managed: `"singer_only"` or `"two_versions"`
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub audio_mode: Option<String>,
    /// True when the karaoke audio was created by vocal removal from the singer track (shared timeline)
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub karaoke_from_singer: Option<bool>,
    /// True when the singer version was recorded while the karaoke version played (shared timeline)
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub singer_recorded: Option<bool>,
    /// Seconds the saved karaoke audio lost at its start compared with the full-length one
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub audio_trim_start: Option<f64>,

    // How the song looks: `blank`, `aurora`, `spotlight` or `ai`, and its colors (#rrggbb; a missing or invalid one is the
    // show's)
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub theme: Option<String>,
    /// Optional custom prompt used when generating an AI background image
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub theme_prompt: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub bg_color: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text_color: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub title_color: Option<String>,
    /// Color of a box behind the text; absent = transparent
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub text_bg_color: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub glow_color: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub light_color: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub highlight_color: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub stage_brightness: Option<f64>,
    /// Text color (#rrggbb) the stored AI background image was generated for, so the studio can warn if text_color changes
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub background_text_color: Option<String>,
    /// How lyrics advance during playback and exports: absent / `"verse"` (verse-by-verse) or `"scroll"` (step-up scrolling window)
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub lyrics_display: Option<String>,

    #[serde(
        default,
        deserialize_with = "lenient::float",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated_at: Option<f64>,

    // What the storage finds in the song's folder (and writes into song.json as well)
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_audio: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_background: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_singer: Option<bool>,
    /// The karaoke audio before it was cut to the part the singer sang (kept so the recording can be made longer)
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_full_audio: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_transcript: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient::boolean",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_video: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub audio_filename: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub audio_path: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub singer_path: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub full_audio_path: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub video_path: Option<String>,

    /// Karaoke key transposition in semitones (-6..=6); absent or 0 = original pitch (used for uniform single-pitch songs)
    #[serde(
        default,
        deserialize_with = "lenient::integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub pitch_semitones: Option<i32>,
    /// Multi-part karaoke pitch sections (contiguous piecewise-constant pitch map); absent when uniform or unshifted
    #[serde(
        default,
        deserialize_with = "lenient::list",
        skip_serializing_if = "Option::is_none"
    )]
    pub pitch_segments: Option<Vec<PitchSegment>>,
    #[serde(skip)]
    pub pitched_audio_path: Option<String>,
    #[serde(skip)]
    pub pitched_video_path: Option<String>,

    /// Temporary AI preparation review badge ("needs_review" | "needs_attention"); cleared when the user approves.
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub ai_review_status: Option<String>,
    /// Short Hebrew summary from the AI preparation agent; cleared when the user approves.
    #[serde(
        default,
        deserialize_with = "lenient::string",
        skip_serializing_if = "Option::is_none"
    )]
    pub ai_review_summary: Option<String>,
    /// Expandable Studio Review Banner details (notes, issues, lyrics diff, action log, tried videos, cost);
    /// persisted across restarts while unapproved and cleared automatically when the user approves.
    #[serde(
        default,
        deserialize_with = "lenient::object_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub ai_review_details: Option<crate::agent_sessions::AiReviewDetails>,

    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Song {
    /// A song from JSON as the page sent it or a file holds it. It never fails: what is not a song is an empty one.
    pub fn from_value(value: Value) -> Song {
        serde_json::from_value(value).unwrap_or_default()
    }

    pub fn from_dict(dict: Map<String, Value>) -> Song {
        Song::from_value(Value::Object(dict))
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or("")
    }

    pub fn artist(&self) -> &str {
        self.artist.as_deref().unwrap_or("")
    }

    pub fn has_audio(&self) -> bool {
        self.has_audio.unwrap_or(false)
    }

    pub fn has_video(&self) -> bool {
        self.has_video.unwrap_or(false)
    }

    pub fn audio_mode(&self) -> Option<&str> {
        self.audio_mode.as_deref().filter(|s| !s.is_empty())
    }

    pub fn karaoke_from_singer(&self) -> bool {
        self.karaoke_from_singer.unwrap_or(false)
    }

    pub fn singer_recorded(&self) -> bool {
        self.singer_recorded.unwrap_or(false)
    }

    /// True when the song uses the Step-Up Scrolling Window lyrics display mode (default when omitted).
    pub fn uses_scrolling_lyrics(&self) -> bool {
        self.lyrics_display.as_deref() != Some("verse")
    }

    /// True when the singer and karaoke tracks share one timeline (recorded over the karaoke or derived from the singer)
    pub fn shares_singer_timeline(&self) -> bool {
        self.singer_recorded() || self.karaoke_from_singer()
    }

    /// Seconds the saved karaoke audio lost at its start compared with the full-length one (`0.0` when untrimmed)
    pub fn audio_trim_start(&self) -> f64 {
        self.audio_trim_start
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    }

    /// Karaoke key shift in semitones (`-6..=6`), `0` when original pitch (or when multi-part `pitch_segments` is used)
    pub fn pitch_semitones(&self) -> i32 {
        crate::pitch::clamp_semitones(self.pitch_semitones.unwrap_or(0))
    }

    /// Canonical piecewise-constant karaoke pitch profile for the song (always >= 1 entry starting at `0.0`).
    pub fn pitch_profile(&self) -> Vec<crate::pitch::PitchPoint> {
        let base = self.pitch_semitones();
        if let Some(segs) = &self.pitch_segments {
            let points: Vec<crate::pitch::PitchPoint> = segs
                .iter()
                .filter_map(|s| {
                    let t = s.start_time.filter(|v| v.is_finite() && *v >= 0.0)?;
                    let semi = crate::pitch::clamp_semitones(s.semitones.unwrap_or(0));
                    Some(crate::pitch::PitchPoint {
                        start_time: t,
                        semitones: semi,
                    })
                })
                .collect();
            if !points.is_empty() {
                return crate::pitch::normalize_profile(&points, base);
            }
        }
        crate::pitch::uniform_profile(base)
    }

    /// True when any part of the song has a non-zero pitch shift.
    pub fn has_pitch_shift(&self) -> bool {
        crate::pitch::has_shift(&self.pitch_profile())
    }

    /// Stores a canonical pitch profile onto `pitch_semitones` / `pitch_segments`:
    /// - unshifted (`[0.0: 0]`): both fields omitted
    /// - uniform (`[0.0: s]`): `pitch_semitones = Some(s)`, `pitch_segments = None`
    /// - multi-part (>= 2 distinct sections): `pitch_semitones = None`, `pitch_segments = Some(...)`
    pub fn set_pitch_profile(&mut self, profile: &[crate::pitch::PitchPoint]) {
        let norm = crate::pitch::normalize_profile(profile, 0);
        if norm.len() <= 1 {
            let s = norm.first().map_or(0, |p| p.semitones);
            self.pitch_semitones = (s != 0).then_some(s);
            self.pitch_segments = None;
        } else {
            self.pitch_semitones = None;
            self.pitch_segments = Some(
                norm.into_iter()
                    .map(|p| PitchSegment {
                        start_time: Some(p.start_time),
                        semitones: Some(p.semitones),
                        extra: Map::new(),
                    })
                    .collect(),
            );
        }
    }

    /// Normalizes `pitch_semitones` and `pitch_segments` into canonical storage form.
    pub fn normalize_pitch(&mut self) {
        let profile = self.pitch_profile();
        self.set_pitch_profile(&profile);
    }

    /// Shifts `pitch_segments` after the first `cut_from` seconds of audio are removed and `length` seconds remain.
    pub fn shift_pitch_times(&mut self, cut_from: f64, length: f64) {
        let shifted = crate::pitch::shift_profile_times(&self.pitch_profile(), cut_from, length);
        self.set_pitch_profile(&shifted);
    }

    /// A karaoke video imported as it is (`source` "video" and the file found): shown and exported as it is, with no
    /// lyrics or timing.
    pub fn is_video(&self) -> bool {
        self.source.as_deref() == Some("video")
            && self.video_path.as_deref().is_some_and(|p| !p.is_empty())
    }

    /// The file of the imported video, when the song is one and the file is there
    pub fn imported_video_path(&self) -> Option<PathBuf> {
        if !self.is_video() {
            return None;
        }
        self.video_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
    }

    /// The imported video file to play or export: the pitch-shifted copy when the song has a pitch shift and it is
    /// present, else the original video file.
    pub fn effective_video_file(&self) -> Option<PathBuf> {
        if !self.is_video() {
            return None;
        }
        if self.has_pitch_shift() {
            if let Some(p) = self
                .pitched_video_path
                .as_deref()
                .map(PathBuf::from)
                .filter(|p| p.exists())
            {
                return Some(p);
            }
        }
        self.imported_video_path()
    }

    /// The song's original (unpitched) karaoke audio, when its file is there
    pub fn audio_file(&self) -> Option<PathBuf> {
        self.audio_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
    }

    /// The karaoke audio file to play or export: the pitch-shifted copy when the song has a pitch shift and it is
    /// present, else the original karaoke audio.
    pub fn effective_audio_file(&self) -> Option<PathBuf> {
        if self.has_pitch_shift() {
            if let Some(p) = self
                .pitched_audio_path
                .as_deref()
                .map(PathBuf::from)
                .filter(|p| p.exists())
            {
                return Some(p);
            }
        }
        self.audio_file()
    }

    /// Pick which hida (if any) to show before this song given the performance's global level
    /// (`"none" | "easy" | "hard"`) and this item's override (`"inherit" | "none" | "specific"` + optional `hida_id`).
    /// Symmetric fallback: if `easy` is chosen and only `hard` exists, pick `hard` (and vice versa).
    pub fn resolve_hida(
        &self,
        perf_level: &str,
        item_mode: Option<&str>,
        item_hida_id: Option<&str>,
    ) -> Option<&Hida> {
        if self.hidot.is_empty() {
            return None;
        }
        match item_mode.unwrap_or("inherit") {
            "none" => None,
            "specific" => {
                let id = item_hida_id?;
                self.hidot.iter().find(|h| h.id == id)
            }
            _ => match perf_level {
                "easy" => self
                    .hidot
                    .iter()
                    .find(|h| !h.is_hard())
                    .or_else(|| self.hidot.first()),
                "hard" => self
                    .hidot
                    .iter()
                    .find(|h| h.is_hard())
                    .or_else(|| self.hidot.first()),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn song(v: Value) -> Song {
        Song::from_value(v)
    }

    #[test]
    fn cutting_the_start_moves_the_times_and_drops_verses_outside() {
        let verse = |v: Value| Verse::from_value(v);
        // the first 10 s were cut off, 50 s are left
        let mut inside = verse(json!({"text": "a", "start_time": 20.0, "end_time": 30.0,
            "lines": [{"text": "a", "start_time": 20.0, "end_time": 30.0,
                "words": [{"text": "a", "start_time": 21.5, "end_time": 25.0}]}]}));
        inside.shift_times(10.0, 50.0);
        assert_eq!(
            (inside.start_time, inside.end_time),
            (Some(10.0), Some(20.0))
        );
        let line = &inside.lines.as_ref().unwrap()[0];
        let word = &line.words.as_ref().unwrap()[0];
        assert_eq!((word.start_time, word.end_time), (Some(11.5), Some(15.0)));

        // a verse that began before the cut starts at 0
        let mut partly = verse(json!({"text": "b", "start_time": 5.0, "end_time": 14.0}));
        partly.shift_times(10.0, 50.0);
        assert_eq!((partly.start_time, partly.end_time), (Some(0.0), Some(4.0)));

        // wholly before the cut, or after the new end: untimed, with its words
        let mut before =
            verse(json!({"text": "c", "start_time": 2.0, "end_time": 9.0, "lines": []}));
        before.shift_times(10.0, 50.0);
        assert!(before.start_time.is_none() && before.end_time.is_none() && before.lines.is_none());
        let mut unended = verse(json!({"text": "d", "start_time": 4.0}));
        unended.shift_times(10.0, 50.0);
        assert!(unended.start_time.is_none());
        let mut after = verse(json!({"text": "e", "start_time": 65.0, "end_time": 70.0}));
        after.shift_times(10.0, 50.0);
        assert!(after.start_time.is_none());

        // an end past the new end is held at it; an untimed verse stays as it is
        let mut long = verse(json!({"text": "f", "start_time": 50.0, "end_time": 70.0}));
        long.shift_times(10.0, 50.0);
        assert_eq!((long.start_time, long.end_time), (Some(40.0), Some(50.0)));
        let mut untimed = verse(json!({"text": "g"}));
        untimed.shift_times(10.0, 50.0);
        assert_eq!(untimed.text(), "g");
    }

    #[test]
    fn bpm_is_missing_null_or_a_number() {
        assert_eq!(song(json!({})).bpm, Bpm::NotDetected);
        assert_eq!(song(json!({"bpm": null})).bpm, Bpm::NoneFound);
        assert_eq!(song(json!({"bpm": 120})).bpm, Bpm::Value(120.0));
        assert_eq!(song(json!({"bpm": 98.5})).bpm, Bpm::Value(98.5));
        // anything else is not a tempo: it is looked for again
        assert_eq!(song(json!({"bpm": "fast"})).bpm, Bpm::NotDetected);
        assert_eq!(song(json!({"bpm": [1]})).bpm, Bpm::NotDetected);
        assert_eq!(song(json!({"bpm": true})).bpm, Bpm::NotDetected);
    }

    #[test]
    fn bpm_is_written_back_as_it_was_read() {
        for text in [
            r#"{"title":"a","verses":[]}"#,
            r#"{"title":"a","verses":[],"bpm":null}"#,
            r#"{"title":"a","verses":[],"bpm":97.5}"#,
        ] {
            let value: Value = serde_json::from_str(text).unwrap();
            let back = song(value.clone()).to_value();
            assert_eq!(back.get("bpm"), value.get("bpm"), "{}", text);
            assert_eq!(
                back.as_object().unwrap().contains_key("bpm"),
                value.as_object().unwrap().contains_key("bpm")
            );
        }
    }

    #[test]
    fn a_tempo_set_by_the_program_is_rounded_to_a_tenth() {
        assert_eq!(Bpm::known(Some(101.23)), Bpm::Value(101.2));
        assert_eq!(Bpm::known(None), Bpm::NoneFound);
        assert_eq!(Bpm::Value(5.0).value(), Some(5.0));
        assert_eq!(Bpm::NoneFound.value(), None);
    }

    #[test]
    fn fields_the_types_do_not_name_survive() {
        let input = json!({
            "id": "a", "title": "T", "verses": [{"id": 1, "text": "x", "start_time": 1.5, "mood": "sad",
                "lines": [{"text": "x", "words": [{"text": "x", "start_time": 1.5, "end_time": 2, "color": "red"}], "note": 1}]}],
            "tags": ["Classics"], "future_field": {"nested": [1, 2]}
        });
        let parsed = song(input.clone());
        assert_eq!(parsed.extra.get("tags"), Some(&input["tags"]));
        assert_eq!(
            parsed.extra.get("future_field"),
            Some(&input["future_field"])
        );
        let back = parsed.to_value();
        assert_eq!(back["tags"], input["tags"]);
        assert_eq!(back["future_field"], input["future_field"]);
        assert_eq!(back["verses"][0]["mood"], json!("sad"));
        assert_eq!(back["verses"][0]["lines"][0]["note"], json!(1));
        assert_eq!(
            back["verses"][0]["lines"][0]["words"][0]["color"],
            json!("red")
        );
        assert_eq!(back["verses"][0]["id"], json!(1));
    }

    #[test]
    fn supported_song_fields_are_typed_and_not_stored_in_extra() {
        let input = json!({
            "id": "demo",
            "title": "Demo",
            "audio_mode": "singer_only",
            "karaoke_from_singer": true,
            "singer_recorded": false,
            "singer_youtube_url": "https://www.youtube.com/watch?v=abc12345678",
            "background_text_color": "#112233",
            "theme_prompt": "warm sunset over sea",
            "audio_trim_start": 4.25,
            "convert_from_video": true
        });
        let s = song(input);
        assert!(
            s.extra.is_empty(),
            "supported fields should not spill into extra: {:?}",
            s.extra
        );
        assert_eq!(s.audio_mode(), Some("singer_only"));
        assert_eq!(s.karaoke_from_singer, Some(true));
        assert!(s.karaoke_from_singer());
        assert_eq!(s.singer_recorded, Some(false));
        assert!(!s.singer_recorded());
        assert!(s.shares_singer_timeline());
        assert_eq!(
            s.singer_youtube_url.as_deref(),
            Some("https://www.youtube.com/watch?v=abc12345678")
        );
        assert_eq!(s.background_text_color.as_deref(), Some("#112233"));
        assert_eq!(s.theme_prompt.as_deref(), Some("warm sunset over sea"));
        assert_eq!(s.audio_trim_start, Some(4.25));
        assert_eq!(s.audio_trim_start(), 4.25);
        assert_eq!(s.convert_from_video, Some(true));

        let back = s.to_value();
        assert_eq!(back["audio_mode"], json!("singer_only"));
        assert_eq!(back["karaoke_from_singer"], json!(true));
        assert_eq!(back["singer_recorded"], json!(false));
        assert_eq!(
            back["singer_youtube_url"],
            json!("https://www.youtube.com/watch?v=abc12345678")
        );
        assert_eq!(back["background_text_color"], json!("#112233"));
        assert_eq!(back["theme_prompt"], json!("warm sunset over sea"));
        assert_eq!(back["audio_trim_start"], json!(4.25));
        // Transient save flag is never serialized back into song.json or API responses
        assert!(back.get("convert_from_video").is_none());

        // Lenient deserialization drops wrong types without failing
        let bad = song(json!({
            "audio_mode": 42,
            "karaoke_from_singer": "yes",
            "singer_recorded": 1,
            "singer_youtube_url": false,
            "background_text_color": [1, 2],
            "theme_prompt": null,
            "audio_trim_start": "not-a-number",
            "convert_from_video": "yes"
        }));
        assert!(bad.extra.is_empty());
        assert_eq!(bad.audio_mode, None);
        assert_eq!(bad.karaoke_from_singer, None);
        assert_eq!(bad.singer_recorded, None);
        assert!(!bad.shares_singer_timeline());
        assert_eq!(bad.singer_youtube_url, None);
        assert_eq!(bad.background_text_color, None);
        assert_eq!(bad.theme_prompt, None);
        assert_eq!(bad.audio_trim_start, None);
        assert_eq!(bad.audio_trim_start(), 0.0);
        assert_eq!(bad.convert_from_video, None);
    }

    #[test]
    fn values_of_the_wrong_type_count_as_missing() {
        let s = song(
            json!({"id": ["x"], "title": 5, "artist": null, "duration": "abc", "theme": false, "has_audio": "yes",
            "verses": [{"text": 3, "start_time": "later"}, "not a verse", 7]}),
        );
        assert_eq!(s.id, "");
        assert_eq!(s.title, None);
        assert_eq!(s.title(), "");
        assert_eq!(s.duration, None);
        assert_eq!(s.theme, None);
        assert_eq!(s.has_audio, None);
        assert_eq!(s.verses.len(), 3);
        assert!(s.verses.iter().all(|v| v.text.is_none() && !v.is_timed()));
        assert_eq!(song(json!({"verses": "none"})).verses.len(), 0);
        assert_eq!(song(json!([1, 2])), Song::default());
    }

    #[test]
    fn numbers_may_be_written_as_text_as_python_read_them() {
        let s = song(
            json!({"duration": "25", "verses": [{"start_time": "2.5", "end_time": true, "lines": [{"start_time": "8", "words": [{"start_time": 1, "end_time": "1.5"}]}]}]}),
        );
        assert_eq!(s.duration, Some(25.0));
        let v = &s.verses[0];
        assert_eq!((v.start_time, v.end_time), (Some(2.5), Some(1.0)));
        let word = &v.lines.as_ref().unwrap()[0].words.as_ref().unwrap()[0];
        assert_eq!((word.start_time, word.end_time), (Some(1.0), Some(1.5)));
    }

    #[test]
    fn the_id_is_text() {
        assert_eq!(song(json!({"id": "abc"})).id, "abc");
        assert_eq!(song(json!({"id": 7})).id, "7");
        assert_eq!(song(json!({"id": 0})).id, "");
        assert_eq!(song(json!({"id": ""})).id, "");
        assert_eq!(song(json!({})).id, "");
        // no id is not written
        assert!(song(json!({"title": "x"})).to_value().get("id").is_none());
    }

    #[test]
    fn a_verse_knows_whether_it_is_timed_and_where_it_ends() {
        let v: Verse = serde_json::from_value(json!({"start_time": 4, "end_time": 0})).unwrap();
        assert!(v.is_timed());
        assert_eq!(v.start(), 4.0);
        assert_eq!(v.end(), None);
        let v: Verse = serde_json::from_value(json!({"end_time": 9.5})).unwrap();
        assert!(!v.is_timed());
        assert_eq!(v.start(), 0.0);
        assert_eq!(v.end(), Some(9.5));
        // a start of 0 is a start
        let v: Verse = serde_json::from_value(json!({"start_time": 0})).unwrap();
        assert!(v.is_timed());
    }

    #[test]
    fn video_songs_need_their_file() {
        let s = song(json!({"source": "video", "video_path": "/somewhere/video.mp4"}));
        assert!(s.is_video());
        assert!(s.imported_video_path().is_none());
        assert!(!song(json!({"source": "video"})).is_video());
        assert!(!song(json!({"video_path": "/x.mp4"})).is_video());
        assert!(!song(json!({"source": "video", "video_path": ""})).is_video());
    }

    #[test]
    fn pitch_semitones_parses_leniently_and_selects_effective_media() {
        assert_eq!(song(json!({})).pitch_semitones(), 0);
        assert_eq!(song(json!({"pitch_semitones": -3})).pitch_semitones(), -3);
        assert_eq!(song(json!({"pitch_semitones": "2"})).pitch_semitones(), 2);
        assert_eq!(song(json!({"pitch_semitones": 99})).pitch_semitones(), 6);
        assert_eq!(song(json!({"pitch_semitones": -99})).pitch_semitones(), -6);
        assert_eq!(song(json!({"pitch_semitones": "bad"})).pitch_semitones(), 0);
        assert_eq!(song(json!({"pitch_semitones": true})).pitch_semitones(), 0);

        let dir = tempfile::tempdir().unwrap();
        let orig = dir.path().join("audio.mp3");
        let pitched = dir.path().join("audio-pitched.mp3");
        std::fs::write(&orig, b"orig").unwrap();
        std::fs::write(&pitched, b"pitched").unwrap();

        let mut s = song(json!({}));
        s.audio_path = Some(orig.to_string_lossy().into_owned());
        s.pitched_audio_path = Some(pitched.to_string_lossy().into_owned());
        // At 0 semitones: always serves original audio
        assert_eq!(s.effective_audio_file().as_deref(), Some(orig.as_path()));
        // At non-zero semitones: serves pitched copy when present
        s.pitch_semitones = Some(-2);
        assert_eq!(s.effective_audio_file().as_deref(), Some(pitched.as_path()));
        // Missing pitched copy falls back cleanly to original
        s.pitched_audio_path = None;
        assert_eq!(s.effective_audio_file().as_deref(), Some(orig.as_path()));
    }

    #[test]
    fn pitch_segments_parse_normalize_shift_and_select_effective_media() {
        let mut s = song(json!({
            "pitch_segments": [
                {"start_time": "45.5", "semitones": "-2"},
                {"start_time": 0, "semitones": 0},
                {"start_time": 90, "semitones": 99}
            ]
        }));
        assert!(s.has_pitch_shift());
        s.normalize_pitch();
        assert_eq!(s.pitch_semitones, None);
        let segs = s.pitch_segments.as_ref().unwrap();
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].start_time, Some(0.0));
        assert_eq!(segs[0].semitones, Some(0));
        assert_eq!(segs[1].start_time, Some(45.5));
        assert_eq!(segs[1].semitones, Some(-2));
        assert_eq!(segs[2].start_time, Some(90.0));
        assert_eq!(segs[2].semitones, Some(6));

        // Audio cut from 50s, keeping 60s -> starts at -2, transitions to +6 at 40s
        s.shift_pitch_times(50.0, 60.0);
        let segs = s.pitch_segments.as_ref().unwrap();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].start_time, Some(0.0));
        assert_eq!(segs[0].semitones, Some(-2));
        assert_eq!(segs[1].start_time, Some(40.0));
        assert_eq!(segs[1].semitones, Some(6));

        // Effective audio selects pitched file even though pitch_semitones is None
        let dir = tempfile::tempdir().unwrap();
        let orig = dir.path().join("audio.mp3");
        let pitched = dir.path().join("audio-pitched.mp3");
        std::fs::write(&orig, b"orig").unwrap();
        std::fs::write(&pitched, b"pitched").unwrap();
        s.audio_path = Some(orig.to_string_lossy().into_owned());
        s.pitched_audio_path = Some(pitched.to_string_lossy().into_owned());
        assert_eq!(s.effective_audio_file().as_deref(), Some(pitched.as_path()));

        // Uniform multi-segment list collapses cleanly back into pitch_semitones
        let mut uniform = song(json!({
            "pitch_segments": [
                {"start_time": 0, "semitones": -3},
                {"start_time": 30, "semitones": -3}
            ]
        }));
        uniform.normalize_pitch();
        assert_eq!(uniform.pitch_semitones, Some(-3));
        assert_eq!(uniform.pitch_segments, None);
    }
}
