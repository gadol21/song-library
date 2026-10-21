//! Reading a CSV list of songs to import as karaoke videos: one song per row, with columns for the song's name and the
//! artist, and optionally a YouTube link (a row without one gets a YouTube search, see `server::import_csv_start`).
//! The columns are found by the names in the first row, in English or Hebrew, in any order; a column without a name that
//! holds a YouTube link is taken as the link.

use crate::html_text::decode_page;
use crate::karaoke_search::compact;

/// One song of the list
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The row's number in the file (the header is row 1), for messages
    pub line: usize,
    pub title: String,
    pub artist: String,
    /// A YouTube link, or empty when the song has to be searched
    pub url: String,
}

const TITLE_NAMES: &[&str] = &[
    "song",
    "songname",
    "songtitle",
    "title",
    "track",
    "trackname",
    "שיר",
    "שםהשיר",
    "שםשיר",
    "שירים",
];
const ARTIST_NAMES: &[&str] = &[
    "artist",
    "artistname",
    "singer",
    "performer",
    "אמן",
    "שםהאמן",
    "האמן",
    "זמר",
    "הזמר",
    "מבצע",
    "המבצע",
    "שםהמבצע",
    "אמןמבצע",
];
const URL_NAMES: &[&str] = &[
    "youtube",
    "youtubeurl",
    "youtubelink",
    "youtubevideo",
    "url",
    "link",
    "video",
    "videourl",
    "videolink",
    "יוטיוב",
    "קישור",
    "לינק",
    "סרטון",
    "קישוריוטיוב",
    "קישורליוטיוב",
    "סרטוןיוטיוב",
];

/// The file's text: UTF-8 (with or without a byte order mark), else Windows-1255 as Excel saves Hebrew CSV in Israel.
pub fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => decode_page(bytes, Some("windows-1255")),
    }
}

/// The separator the first line uses: a comma, or a semicolon or tab as Excel writes them in some countries.
fn delimiter(text: &str) -> char {
    let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    [',', ';', '\t']
        .into_iter()
        .max_by_key(|d| (first_line.matches(*d).count(), *d == ','))
        .unwrap_or(',')
}

/// The records of a CSV text (RFC 4180: quoted fields may hold separators, doubled quotes and line breaks), with the
/// blank ones left out. Each comes with its number in the file.
fn records(text: &str) -> Vec<(usize, Vec<String>)> {
    let sep = delimiter(text);
    let mut out = Vec::new();
    let (mut record, mut field) = (Vec::new(), String::new());
    let (mut quoted, mut number) = (false, 1);
    let mut chars = text.chars().peekable();
    let mut finish = |record: &mut Vec<String>, field: &mut String, number: &mut usize| {
        record.push(std::mem::take(field));
        let fields = std::mem::take(record);
        if fields.iter().any(|f| !f.trim().is_empty()) {
            out.push((*number, fields));
        }
        *number += 1;
    };
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            c if c == sep && !quoted => record.push(std::mem::take(&mut field)),
            '\r' | '\n' if !quoted => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                finish(&mut record, &mut field, &mut number);
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !record.is_empty() {
        finish(&mut record, &mut field, &mut number);
    }
    out
}

/// A column's name for comparing: lowercase letters and digits only
fn column_key(name: &str) -> String {
    compact(name)
}

fn find_column(header: &[String], names: &[&str]) -> Option<usize> {
    header
        .iter()
        .position(|h| names.contains(&column_key(h).as_str()))
}

fn looks_like_youtube(s: &str) -> bool {
    let s = s.trim().to_lowercase();
    s.contains("youtube.com/") || s.contains("youtu.be/")
}

/// The songs of a CSV file. The first row names the columns; it must have the song's and the artist's.
pub fn parse(bytes: &[u8]) -> Result<Vec<Row>, String> {
    let all = records(&decode(bytes));
    let Some(((_, header), rest)) = all.split_first() else {
        return Err("קובץ ה-CSV ריק".into());
    };
    let (title_col, artist_col) = (
        find_column(header, TITLE_NAMES),
        find_column(header, ARTIST_NAMES),
    );
    let (Some(title_col), Some(artist_col)) = (title_col, artist_col) else {
        let names = header
            .iter()
            .map(|h| h.trim())
            .filter(|h| !h.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "בשורה הראשונה צריכות להיות עמודות בשם \"שיר\" ו\"אמן\" (או song ו-artist). נמצאו: {}",
            if names.is_empty() {
                "אין שמות עמודות"
            } else {
                &names
            }
        ));
    };
    let url_col = find_column(header, URL_NAMES);
    let cell = |fields: &[String], col: usize| {
        fields
            .get(col)
            .map(|f| f.trim().to_string())
            .unwrap_or_default()
    };
    Ok(rest
        .iter()
        .map(|(line, fields)| {
            let mut url = url_col.map(|c| cell(fields, c)).unwrap_or_default();
            if url.is_empty() {
                // A link in a column with no name
                url = fields
                    .iter()
                    .map(|f| f.trim())
                    .find(|f| looks_like_youtube(f))
                    .unwrap_or("")
                    .to_string();
            }
            Row {
                line: *line,
                title: cell(fields, title_col),
                artist: cell(fields, artist_col),
                url,
            }
        })
        .collect())
}

/// Is the library song (`have_title` by `have_artist`) the one this row asks for? The same artist, and the title either as
/// written or with the artist added (how `library_title` names a song whose title another artist's song already has).
pub fn is_same_song(title: &str, artist: &str, have_title: &str, have_artist: &str) -> bool {
    compact(artist) == compact(have_artist)
        && [compact(title), compact(&with_artist(title, artist))].contains(&compact(have_title))
}

fn with_artist(title: &str, artist: &str) -> String {
    format!("{} ({})", title, artist)
}

/// The title to save a song under: its own, or with the artist added when a song of that name exists (`taken`), as
/// several artists have songs with the same name ("Jump", "Stay").
pub fn library_title(title: &str, artist: &str, taken: impl Fn(&str) -> bool) -> String {
    if artist.is_empty() || !taken(title) {
        title.to_string()
    } else {
        with_artist(title, artist)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(rows: &[Row]) -> Vec<(&str, &str, &str)> {
        rows.iter()
            .map(|r| (r.title.as_str(), r.artist.as_str(), r.url.as_str()))
            .collect()
    }

    #[test]
    fn the_example_file_format() {
        let csv = "\u{feff}שיר,אמן,,,\r\nDancing Queen,ABBA,,,\r\n\"Jumpin', Jumpin'\",Destiny's Child,,,\r\nBoogie Wonderland,\"Earth, Wind & Fire ft. The Emotions\",,,\r\n\r\n";
        let rows = parse(csv.as_bytes()).unwrap();
        assert_eq!(
            titles(&rows),
            vec![
                ("Dancing Queen", "ABBA", ""),
                ("Jumpin', Jumpin'", "Destiny's Child", ""),
                (
                    "Boogie Wonderland",
                    "Earth, Wind & Fire ft. The Emotions",
                    ""
                )
            ]
        );
        assert_eq!(
            rows.iter().map(|r| r.line).collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
    }

    #[test]
    fn columns_by_name_in_any_order_with_a_link() {
        let csv = "Artist,YouTube,Song\nABBA,https://youtu.be/abc,Waterloo\nBoston,,More Than a Feeling\n";
        assert_eq!(
            titles(&parse(csv.as_bytes()).unwrap()),
            vec![
                ("Waterloo", "ABBA", "https://youtu.be/abc"),
                ("More Than a Feeling", "Boston", "")
            ]
        );
    }

    #[test]
    fn a_link_in_a_column_without_a_name() {
        let csv = "שיר,אמן,,\nWaterloo,ABBA,https://www.youtube.com/watch?v=abc,\nMamma Mia,ABBA,,not a link\n";
        assert_eq!(
            titles(&parse(csv.as_bytes()).unwrap()),
            vec![
                ("Waterloo", "ABBA", "https://www.youtube.com/watch?v=abc"),
                ("Mamma Mia", "ABBA", "")
            ]
        );
    }

    #[test]
    fn semicolons_quotes_and_line_breaks() {
        let csv = "song;artist\n\"Say \"\"hi\"\"\";\"A\nB\"\nplain;x";
        let rows = parse(csv.as_bytes()).unwrap();
        assert_eq!(
            titles(&rows),
            vec![("Say \"hi\"", "A\nB", ""), ("plain", "x", "")]
        );
    }

    #[test]
    fn windows_1255_files() {
        // "שיר,אמן" and "שלום,דנה" in windows-1255
        let bytes = [
            0xF9, 0xE9, 0xF8, b',', 0xE0, 0xEE, 0xEF, b'\n', 0xF9, 0xEC, 0xE5, 0xED, b',', 0xE3,
            0xF0, 0xE4,
        ];
        assert_eq!(titles(&parse(&bytes).unwrap()), vec![("שלום", "דנה", "")]);
    }

    #[test]
    fn a_file_without_the_columns_is_refused() {
        assert!(parse(b"a,b\n1,2\n").unwrap_err().contains("a, b"));
        assert!(parse(b"song\nx\n").is_err());
        assert!(parse(b"\n\n").is_err());
    }

    #[test]
    fn songs_with_the_same_name_by_different_artists() {
        let taken = |t: &str| t == "Jump";
        assert_eq!(
            library_title("Jump", "Van Halen", taken),
            "Jump (Van Halen)"
        );
        assert_eq!(library_title("Stay", "Zedd", taken), "Stay");
        // A song already in the library, under either name
        assert!(is_same_song("Jump", "Van Halen", "Jump", "van halen"));
        assert!(is_same_song(
            "Jump",
            "Van Halen",
            "Jump (Van Halen)",
            "Van Halen"
        ));
        assert!(!is_same_song(
            "Jump",
            "Van Halen",
            "Jump",
            "Pointer Sisters"
        ));
        assert!(!is_same_song(
            "Jump",
            "Van Halen",
            "Jump (Pointer Sisters)",
            "Van Halen"
        ));
    }
}
