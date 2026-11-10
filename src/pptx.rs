//! 16:9 PowerPoint decks for a song or a setlist (the Python app's pptx_generator.py).
//!
//! The package is the one python-pptx produced: its template parts are embedded verbatim (assets/pptx) and the
//! slides are written as the same XML. A song with audio gets it embedded; if its verses are timed the slides
//! also advance by themselves, each shown for exactly its verse, and the audio starts playing on its own.
//! Every slide has decorative music notes in its side margins (`notes.rs`, the same ones the video shows).

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::audio;
use crate::background;
use crate::config::paths;
use crate::notes::{self, Seg};
use crate::py::{self, Dict};
use crate::song::{Song, Verse};
use crate::storage::detect_language;
use crate::text_fit::{fit_font_size, line_height_em};
use crate::theme::{resolve_theme, Theme};

// Text box geometry (inches). python-pptx text boxes have 0.1in side and 0.05in top/bottom insets.
const INSET_X: f64 = 0.1;
const INSET_Y: f64 = 0.05;
const TITLE_BOX: (f64, f64, f64, f64) = (1.5, 2.3, 10.333, 3.5); // left, top, width, height
const HEADER_BOX: (f64, f64, f64, f64) = (1.0, 0.5, 11.333, 0.8);
const VERSE_BOX: (f64, f64, f64, f64) = (1.0, 1.6, 11.333, 5.2);
const VERSE_LINE_SPACING: f64 = 1.25;
// Font size limits (pt)
const MAX_TITLE_PT: f64 = 96.0;
const MAX_HEADER_PT: f64 = 40.0;
const MAX_VERSE_PT: f64 = 110.0;
const MIN_VERSE_PT: f64 = 20.0;
/// Vertical room the song title may use on its slide (the rest is for the show name and artist)
const TITLE_HEIGHT_IN: f64 = 2.0;

/// PowerPoint plays only these formats; anything else is converted to MP3 first.
const AUDIO_CONTENT_TYPES: [(&str, &str); 3] = [
    (".mp3", "audio/mpeg"),
    (".m4a", "audio/mp4"),
    (".wav", "audio/wav"),
];
/// Seconds the title slide is shown when the first verse starts at (almost) 0, so the audio starts on the verse slide
const LEAD_IN_SECONDS: f64 = 3.0;
const MIN_TITLE_SECONDS: f64 = 2.0;
const LAST_VERSE_FALLBACK_SECONDS: f64 = 6.0;

const SLIDE_WIDTH: i64 = 12191695; // Inches(13.333)
const SLIDE_HEIGHT: i64 = 6858000; // Inches(7.5)

const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const XML_DECL: &str = "<?xml version='1.0' encoding='UTF-8' standalone='yes'?>\n";
const REL_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const RT_LAYOUT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
const RT_VIDEO: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/video";
const RT_AUDIO: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/audio";
const RT_MEDIA: &str = "http://schemas.microsoft.com/office/2007/relationships/media";
const RT_IMAGE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const RT_SLIDE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";

/// The parts python-pptx's template contributed unchanged, in the order it wrote them.
macro_rules! asset {
    ($p:literal) => {
        (
            $p,
            include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/pptx/", $p)) as &[u8],
        )
    };
}
const HEAD_PARTS: &[(&str, &[u8])] = &[asset!("docProps/core.xml"), asset!("docProps/app.xml")];
const PRESENTATION_XML: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/pptx/ppt/presentation.xml"
));
const TEMPLATE_PARTS: &[(&str, &[u8])] = &[
    asset!("ppt/presProps.xml"),
    asset!("ppt/viewProps.xml"),
    asset!("ppt/theme/theme1.xml"),
    asset!("ppt/tableStyles.xml"),
    asset!("ppt/slideMasters/slideMaster1.xml"),
    asset!("ppt/slideMasters/_rels/slideMaster1.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout11.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout11.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout1.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout1.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout2.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout2.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout3.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout3.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout4.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout4.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout5.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout5.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout6.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout6.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout7.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout7.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout8.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout8.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout9.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout9.xml.rels"),
    asset!("ppt/slideLayouts/slideLayout10.xml"),
    asset!("ppt/slideLayouts/_rels/slideLayout10.xml.rels"),
    asset!("ppt/printerSettings/printerSettings1.bin"),
];
const PKG_RELS: (&str, &[u8]) = asset!("_rels/.rels");
const THUMBNAIL: (&str, &[u8]) = asset!("docProps/thumbnail.jpeg");
/// A tiny transparent picture: the face of the audio object (PowerPoint hides it while the show runs)
const ICON_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/pptx/ppt/media/image1.png"
));

const CT_SLIDE: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
const STATIC_OVERRIDES: &[(&str, &str)] = &[
    (
        "/docProps/app.xml",
        "application/vnd.openxmlformats-officedocument.extended-properties+xml",
    ),
    (
        "/docProps/core.xml",
        "application/vnd.openxmlformats-package.core-properties+xml",
    ),
    (
        "/ppt/presProps.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.presProps+xml",
    ),
    (
        "/ppt/presentation.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout1.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout10.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout11.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout2.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout3.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout4.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout5.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout6.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout7.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout8.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideLayouts/slideLayout9.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
    ),
    (
        "/ppt/slideMasters/slideMaster1.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml",
    ),
    (
        "/ppt/tableStyles.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.tableStyles+xml",
    ),
    (
        "/ppt/theme/theme1.xml",
        "application/vnd.openxmlformats-officedocument.theme+xml",
    ),
    (
        "/ppt/viewProps.xml",
        "application/vnd.openxmlformats-officedocument.presentationml.viewProps+xml",
    ),
];

/// python-pptx's Inches(): EMU, truncated.
fn inches(v: f64) -> i64 {
    (v * 914400.0) as i64
}

/// Font size attribute: hundredths of a point of Pt(points) (python-pptx: int(points * 12700) // 127).
fn font_sz(points: f64) -> Result<i64, String> {
    let sz = ((points * 12700.0) as i64).div_euclid(127);
    if !(100..=400000).contains(&sz) {
        return Err(format!("font size {} out of range", sz));
    }
    Ok(sz)
}

/// XML text content the way python-pptx/lxml wrote it: control characters as _xHHHH_, then &, <, > escaped.
fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\u{00}'..='\u{08}' | '\u{0b}'..='\u{1f}' => {
                out.push_str(&format!("_x{:04X}_", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

fn xml_attr(s: &str) -> String {
    xml_text(s).replace('"', "&quot;")
}

/// Largest point size at which every block fits inside a text box of the given size (inches).
fn fit_pt(
    blocks: &[Vec<String>],
    box_w_in: f64,
    box_h_in: f64,
    line_spacing: f64,
    max_pt: f64,
) -> f64 {
    fit_font_size(
        blocks,
        (box_w_in - 2.0 * INSET_X) * 72.0,
        (box_h_in - 2.0 * INSET_Y) * 72.0,
        line_height_em() * line_spacing,
        max_pt,
    )
}

fn header_text(song: &Song, verse: &Verse, index: usize, total: usize) -> String {
    let song_title = song.title();
    let verse_text = verse.text();
    let progress = if detect_language(&format!("{}{}", verse_text, song_title)) == "he" {
        // A right-to-left mark after each number keeps PowerPoint from reordering the numbers and spaces
        format!("בית {}\u{200f} מתוך {}\u{200f}", index, total)
    } else {
        format!("Verse {} of {}", index, total)
    };
    format!("{}  •  {}", song_title, progress)
}

fn song_title(song: &Song) -> &str {
    song.title.as_deref().unwrap_or("שיר ללא שם")
}

pub struct Sizes {
    pub title: f64,
    pub header: f64,
    pub verse: f64,
}

/// Point sizes used for every slide of a song: the largest that fit its longest title/header/verse.
pub fn song_font_sizes(song: &Song) -> Sizes {
    let verses = &song.verses;
    let headers: Vec<Vec<String>> = verses
        .iter()
        .enumerate()
        .map(|(i, v)| vec![header_text(song, v, i + 1, verses.len())])
        .collect();
    let blocks: Vec<Vec<String>> = verses.iter().map(Verse::text_lines).collect();
    Sizes {
        title: fit_pt(
            &[vec![song_title(song).to_string()]],
            TITLE_BOX.2,
            TITLE_HEIGHT_IN,
            1.0,
            MAX_TITLE_PT,
        ),
        header: fit_pt(&headers, HEADER_BOX.2, HEADER_BOX.3, 1.0, MAX_HEADER_PT),
        verse: MIN_VERSE_PT.max(fit_pt(
            &blocks,
            VERSE_BOX.2,
            VERSE_BOX.3,
            VERSE_LINE_SPACING,
            MAX_VERSE_PT,
        )),
    }
}

fn hex(color: &str) -> String {
    color.trim_start_matches('#').to_uppercase()
}

/// One slide's XML, built shape by shape as python-pptx did.
struct SlideXml {
    shapes: String,
    next_id: u32,
    transition: Option<String>,
    audio: Option<(u32, usize)>, // (shape id of the audio object, number of slides it plays across)
    video: Option<(u32, f64)>, // (shape id of the video object, its length in seconds): plays by itself when the slide appears
    words: Option<WordAnim>,
    background: Option<String>, // relationship id of the picture that fills the slide
    rels: Vec<(String, String)>, // (type, target); rId1 is the layout
}

impl SlideXml {
    fn new() -> SlideXml {
        SlideXml {
            shapes: String::new(),
            next_id: 2,
            transition: None,
            audio: None,
            video: None,
            words: None,
            background: None,
            rels: vec![(RT_LAYOUT.into(), "../slideLayouts/slideLayout7.xml".into())],
        }
    }

    /// Fill the slide with a picture from /ppt/media (a real slide background, so it is not a shape to click on).
    fn set_background(&mut self, media_name: &str) {
        let rid = self.rel(RT_IMAGE, &format!("../media/{}", media_name));
        self.background = Some(rid);
    }

    fn rect(&mut self, x: i64, y: i64, cx: i64, cy: i64, color: &str) {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Rectangle {n}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="{c}"/></a:solidFill><a:ln><a:noFill/></a:ln></p:spPr><p:style><a:lnRef idx="1"><a:schemeClr val="accent1"/></a:lnRef><a:fillRef idx="3"><a:schemeClr val="accent1"/></a:fillRef><a:effectRef idx="2"><a:schemeClr val="accent1"/></a:effectRef><a:fontRef idx="minor"><a:schemeClr val="lt1"/></a:fontRef></p:style><p:txBody><a:bodyPr rtlCol="0" anchor="ctr"/><a:lstStyle/><a:p><a:pPr algn="ctr"/></a:p></p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            c = hex(color)
        ));
    }

    /// The decorative music notes around the edge, each a freeform shape (one path per part, so overlaps keep one color).
    fn music_notes(&mut self, theme: &Theme) {
        let color = hex(&notes::note_color(theme));
        let (sx, sy) = (SLIDE_WIDTH as f64 / 1280.0, SLIDE_HEIGHT as f64 / 720.0);
        for note in notes::frame_notes() {
            let (l, t, r, b) = notes::bounds(&note);
            let (x, y) = ((l * sx).floor() as i64, (t * sy).floor() as i64);
            let (cx, cy) = ((r * sx).ceil() as i64 - x, (b * sy).ceil() as i64 - y);
            let pt = |px: f64, py: f64| {
                format!(
                    r#"<a:pt x="{}" y="{}"/>"#,
                    (px * sx).round() as i64 - x,
                    (py * sy).round() as i64 - y
                )
            };
            let mut paths = String::new();
            for part in &note {
                paths.push_str(&format!(r#"<a:path w="{}" h="{}">"#, cx, cy));
                for seg in part {
                    match *seg {
                        Seg::Move(px, py) => {
                            paths.push_str(&format!("<a:moveTo>{}</a:moveTo>", pt(px, py)))
                        }
                        Seg::Line(px, py) => {
                            paths.push_str(&format!("<a:lnTo>{}</a:lnTo>", pt(px, py)))
                        }
                        Seg::Cubic(x1, y1, x2, y2, px, py) => paths.push_str(&format!(
                            "<a:cubicBezTo>{}{}{}</a:cubicBezTo>",
                            pt(x1, y1),
                            pt(x2, y2),
                            pt(px, py)
                        )),
                    }
                }
                paths.push_str("<a:close/></a:path>");
            }
            let id = self.next_id;
            self.next_id += 1;
            self.shapes.push_str(&format!(
                r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Music Note {n}"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:custGeom><a:avLst/><a:gdLst/><a:ahLst/><a:cxnLst/><a:rect l="l" t="t" r="r" b="b"/><a:pathLst>{paths}</a:pathLst></a:custGeom><a:solidFill><a:srgbClr val="{c}"/></a:solidFill><a:ln><a:noFill/></a:ln></p:spPr></p:sp>"#,
                id = id,
                n = id - 1,
                x = x,
                y = y,
                cx = cx,
                cy = cy,
                paths = paths,
                c = color
            ));
        }
    }

    fn textbox(&mut self, b: (f64, f64, f64, f64), paragraphs: &[String]) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="TextBox {n}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="square" anchor="ctr"><a:spAutoFit/></a:bodyPr><a:lstStyle/>{p}</p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            x = inches(b.0),
            y = inches(b.1),
            cx = inches(b.2),
            cy = inches(b.3),
            p = paragraphs.concat()
        ));
        id
    }

    /// A box that holds one line of text exactly as wide as its text (no insets, no wrapping, no resizing), so the
    /// text stands where the box does.
    fn word_box(&mut self, b: (f64, f64, f64, f64), paragraph: &str) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.shapes.push_str(&format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="Word {n}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap="none" lIns="0" tIns="0" rIns="0" bIns="0" anchor="ctr"><a:noAutofit/></a:bodyPr><a:lstStyle/>{p}</p:txBody></p:sp>"#,
            id = id,
            n = id - 1,
            x = inches(b.0),
            y = inches(b.1),
            cx = inches(b.2),
            cy = inches(b.3),
            p = paragraph
        ));
        id
    }

    fn rel(&mut self, kind: &str, target: &str) -> String {
        self.rels.push((kind.into(), target.into()));
        format!("rId{}", self.rels.len())
    }

    fn xml(&self) -> String {
        format!(
            r#"{decl}<p:sld {ns}><p:cSld>{bg}<p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>{shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>{tr}{tm}</p:sld>"#,
            decl = XML_DECL,
            ns = NS,
            bg = self.background.as_ref().map_or(String::new(), |rid| format!(
                r#"<p:bg><p:bgPr><a:blipFill dpi="0" rotWithShape="1"><a:blip r:embed="{}"/><a:srcRect/><a:stretch><a:fillRect/></a:stretch></a:blipFill><a:effectLst/></p:bgPr></p:bg>"#,
                rid
            )),
            shapes = self.shapes,
            tr = self.transition.as_deref().unwrap_or(""),
            tm = match self.video {
                Some((shape, seconds)) => video_timing(shape, seconds),
                None => slide_timing(self.audio, self.words.as_ref()).unwrap_or_default(),
            }
        )
    }

    fn rels_xml(&self) -> String {
        let rels: String = self
            .rels
            .iter()
            .enumerate()
            .map(|(i, (t, target))| {
                format!(
                    r#"<Relationship Id="rId{}" Type="{}" Target="{}"/>"#,
                    i + 1,
                    t,
                    target
                )
            })
            .collect();
        format!(
            r#"{}<Relationships xmlns="{}">{}</Relationships>"#,
            XML_DECL, REL_NS, rels
        )
    }
}

struct Para<'a> {
    text: &'a str,
    size_pt: f64,
    bold: bool,
    color: &'a str,
    /// Highlight behind the letters themselves (the song's text background), none = transparent
    highlight: Option<&'a str>,
    space_before_pt: Option<f64>,
    line_spacing: Option<f64>,
}

/// A paragraph's properties: always centered; right-to-left reading order if it has Hebrew.
fn paragraph_props(p: &Para) -> Result<String, String> {
    let align = if detect_language(p.text) == "he" {
        r#"algn="ctr" rtl="1""#
    } else {
        r#"algn="ctr""#
    };
    let mut ppr = String::new();
    if let Some(ls) = p.line_spacing {
        ppr.push_str(&format!(
            r#"<a:lnSpc><a:spcPct val="{}"/></a:lnSpc>"#,
            py::round_int(ls * 100000.0)
        ));
    }
    if let Some(sb) = p.space_before_pt {
        ppr.push_str(&format!(
            r#"<a:spcBef><a:spcPts val="{}"/></a:spcBef>"#,
            font_sz(sb)?
        ));
    }
    ppr.push_str(&format!(
        r#"<a:defRPr sz="{}"{}><a:solidFill><a:srgbClr val="{}"/></a:solidFill><a:latin typeface="Arial"/></a:defRPr>"#,
        font_sz(p.size_pt)?,
        if p.bold { r#" b="1""# } else { "" },
        hex(p.color)
    ));
    Ok(format!("<a:pPr {}>{}</a:pPr>", align, ppr))
}

/// A run's own properties, needed only to carry the highlight (PowerPoint draws it behind the letters of the run alone,
/// not behind the whole box); the rest comes from the paragraph's defaults as before.
fn run_props(p: &Para) -> Result<String, String> {
    let Some(h) = p.highlight else {
        return Ok(String::new());
    };
    Ok(format!(
        r#"<a:rPr sz="{}"{}><a:solidFill><a:srgbClr val="{}"/></a:solidFill><a:highlight><a:srgbClr val="{}"/></a:highlight><a:latin typeface="Arial"/></a:rPr>"#,
        font_sz(p.size_pt)?,
        if p.bold { r#" b="1""# } else { "" },
        hex(p.color),
        hex(h)
    ))
}

fn paragraph(p: &Para) -> Result<String, String> {
    // Runs split at line breaks; empty runs are left out
    let mut runs = String::new();
    for (i, piece) in p.text.split(['\n', '\u{0b}']).enumerate() {
        if i > 0 {
            runs.push_str("<a:br/>");
        }
        if !piece.is_empty() {
            runs.push_str(&format!(
                "<a:r>{}<a:t>{}</a:t></a:r>",
                run_props(p)?,
                xml_text(piece)
            ));
        }
    }
    Ok(format!("<a:p>{}{}</a:p>", paragraph_props(p)?, runs))
}

/// The shapes of a title slide: the accent line and the box with the show's name, the song's title and the artist.
/// Returns their ids (line, box).
fn add_title_shapes(
    s: &mut SlideXml,
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    perf_title: &str,
) -> Result<(u32, u32), String> {
    let line = s.next_id;
    s.rect(
        inches(1.5),
        inches(1.8),
        inches(10.333),
        inches(0.08),
        &theme.title_color,
    );
    let mut paras = Vec::new();
    if !perf_title.is_empty() {
        paras.push(paragraph(&Para {
            text: perf_title,
            size_pt: 20.0,
            bold: false,
            color: &theme.text_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: None,
            line_spacing: None,
        })?);
    }
    paras.push(paragraph(&Para {
        text: song_title(song),
        size_pt: sizes.title,
        bold: true,
        color: &theme.title_color,
        highlight: theme.text_bg_color.as_deref(),
        space_before_pt: Some(14.0),
        line_spacing: None,
    })?);
    let artist = song.artist();
    if !artist.is_empty() {
        paras.push(paragraph(&Para {
            text: artist,
            size_pt: 32.0,
            bold: false,
            color: &theme.text_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: Some(10.0),
            line_spacing: None,
        })?);
    }
    Ok((line, s.textbox(TITLE_BOX, &paras)))
}

/// A stylish title slide introducing the song.
fn title_slide(
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    perf_title: &str,
    bg: Option<&str>,
) -> Result<SlideXml, String> {
    let mut s = SlideXml::new();
    match bg {
        Some(name) => s.set_background(name),
        None => s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, &theme.bg_color),
    }
    s.music_notes(theme);
    add_title_shapes(&mut s, song, theme, sizes, perf_title)?;
    Ok(s)
}

/// The paragraphs of a verse's lyrics box, one per line, in the given color.
fn verse_paragraphs(
    verse: &Verse,
    sizes: &Sizes,
    color: &str,
    highlight: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut paras = Vec::new();
    for line in verse.text_lines() {
        paras.push(paragraph(&Para {
            text: &line,
            size_pt: sizes.verse,
            bold: true,
            color,
            highlight,
            space_before_pt: None,
            line_spacing: Some(VERSE_LINE_SPACING),
        })?);
    }
    if paras.is_empty() {
        // python-pptx's new text box starts with one empty paragraph
        paras.push("<a:p/>".into());
    }
    Ok(paras)
}

/// A verse slide with the song header and progress indicator.
fn verse_slide(
    song: &Song,
    verse: &Verse,
    index: usize,
    total: usize,
    theme: &Theme,
    sizes: &Sizes,
    bg: Option<&str>,
) -> Result<SlideXml, String> {
    let mut s = SlideXml::new();
    match bg {
        Some(name) => s.set_background(name),
        None => s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, &theme.bg_color),
    }
    s.music_notes(theme);
    let header = header_text(song, verse, index, total);
    let p = paragraph(&Para {
        text: &header,
        size_pt: sizes.header,
        bold: true,
        color: &theme.title_color,
        highlight: theme.text_bg_color.as_deref(),
        space_before_pt: None,
        line_spacing: None,
    })?;
    s.textbox(HEADER_BOX, &[p]);
    s.rect(
        inches(1.0),
        inches(1.3),
        inches(11.333),
        inches(0.02),
        &theme.title_color,
    );
    let paras = verse_paragraphs(
        verse,
        sizes,
        &theme.text_color,
        theme.text_bg_color.as_deref(),
    )?;
    s.textbox(VERSE_BOX, &paras);
    Ok(s)
}

/// A song on one slide, timed like its audio: the whole timeline of the song runs from the moment the slide appears,
/// together with the audio that starts then, so the lyrics cannot drift from the music as slides change one after the
/// other (every change of slide used to add PowerPoint's own delay to the slides after it). The title is shown until the
/// first verse appears (if the audio starts on the title), and every verse's shapes (its header, its words, the colored
/// copies of them) appear when the verse does (`SlidePlan::verse_appears`) and disappear when the next verse appears.
/// A verse whose words are not timed is shown as an ordinary lyrics box.
fn song_slide(
    song: &Song,
    theme: &Theme,
    sizes: &Sizes,
    perf_title: &str,
    bg: Option<&str>,
    plan: &SlidePlan,
) -> Result<SlideXml, String> {
    let verses = &song.verses;
    let color = crate::theme::highlight_color(song, &theme.text_color);
    let ms = |t: f64| py::round_int((t * 1000.0).max(0.0));
    let mut s = SlideXml::new();
    match bg {
        Some(name) => s.set_background(name),
        None => s.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, &theme.bg_color),
    }
    s.music_notes(theme);
    let mut anim = WordAnim {
        appear: Vec::new(),
        exit: Vec::new(),
    };
    let first = plan.verse_appears.first().copied().unwrap_or(0.0);
    if plan.audio_on_title {
        let (line, text) = add_title_shapes(&mut s, song, theme, sizes, perf_title)?;
        anim.exit.push((line, ms(first)));
        anim.exit.push((text, ms(first)));
    }
    // The line under the verses' headers is there from the first verse on
    let rule = s.next_id;
    s.rect(
        inches(1.0),
        inches(1.3),
        inches(11.333),
        inches(0.02),
        &theme.title_color,
    );
    anim.appear.push((rule, ms(first)));
    for (i, verse) in verses.iter().enumerate() {
        let shows = plan.verse_appears[i];
        let hides = plan.verse_appears.get(i + 1).copied();
        // Shapes that come and go with the verse, and the colored copies that appear one by one while it is sung
        let mut with_verse: Vec<u32> = Vec::new();
        let mut copies: Vec<u32> = Vec::new();
        let header = header_text(song, verse, i + 1, verses.len());
        let p = paragraph(&Para {
            text: &header,
            size_pt: sizes.header,
            bold: true,
            color: &theme.title_color,
            highlight: theme.text_bg_color.as_deref(),
            space_before_pt: None,
            line_spacing: None,
        })?;
        with_verse.push(s.textbox(HEADER_BOX, &[p]));
        match crate::word_fill::plan_verse(verse, sizes.verse, VERSE_BOX.2) {
            Some(words) => {
                for b in &words.base {
                    let mut p = paragraph(&Para {
                        text: &b.text,
                        size_pt: sizes.verse,
                        bold: true,
                        color: &theme.text_color,
                        highlight: theme.text_bg_color.as_deref(),
                        space_before_pt: None,
                        line_spacing: None,
                    })?;
                    if b.rtl_paragraph && !p.contains(r#"rtl="1""#) {
                        p = p.replacen(r#"algn="ctr""#, r#"algn="ctr" rtl="1""#, 1);
                    }
                    with_verse.push(s.word_box(
                        word_rect(b.left, b.right, b.line, words.lines, sizes.verse),
                        &p,
                    ));
                }
                for step in crate::word_fill::steps(&words.parts, STEP_SECONDS, MAX_STEPS_PER_VERSE)
                {
                    let part = &words.parts[step.part];
                    let fill = part_fill(&color, step.progress, part.rtl);
                    let shape = s.word_box(
                        word_rect(part.left, part.right, part.line, words.lines, sizes.verse),
                        &part_paragraph(&part.text, sizes.verse, &fill, part.rtl_paragraph)?,
                    );
                    anim.appear.push((shape, ms(step.at)));
                    copies.push(shape);
                }
            }
            None => {
                let paras = verse_paragraphs(
                    verse,
                    sizes,
                    &theme.text_color,
                    theme.text_bg_color.as_deref(),
                )?;
                with_verse.push(s.textbox(VERSE_BOX, &paras));
            }
        }
        for &shape in &with_verse {
            anim.appear.push((shape, ms(shows)));
        }
        if let Some(hides) = hides {
            for &shape in with_verse.iter().chain(&copies) {
                anim.exit.push((shape, ms(hides)));
            }
        }
    }
    s.words = Some(anim);
    Ok(s)
}

pub struct SlidePlan {
    pub title: f64,
    pub verses: Vec<f64>,
    pub audio_on_title: bool,
    /// Song time (seconds into the audio) at which each verse's slide appears
    pub verse_appears: Vec<f64>,
}

/// Seconds each of the song's slides is shown so the deck follows the audio, or None if the verses have no timings.
///
/// A verse slide lasts from its appearing (up to 3 s before its first word, never before the previous verse is sung out,
/// see `video::slide_starts`) to the next slide's appearing, so the slides never drift from the audio; the last one lasts
/// until the end of the audio, else its end_time. The audio starts on the title slide, which then lasts until the first
/// verse appears (at least `MIN_TITLE_SECONDS`); if the first verse starts (almost) at 0 the title slide is a short
/// lead-in and the audio starts on the first verse slide.
pub fn slide_durations(song: &Song, audio_length: f64) -> Option<SlidePlan> {
    let verses = &song.verses;
    if verses.is_empty() {
        return None;
    }
    let mut starts = Vec::new();
    for v in verses {
        starts.push(v.start_time?);
    }
    if starts.windows(2).any(|w| w[1] < w[0]) {
        return None;
    }
    let last_start = *starts.last().unwrap();
    let last_end = verses.last().unwrap().end_time;
    let end = match last_end {
        _ if audio_length > last_start => audio_length,
        Some(e) if e > last_start => e,
        _ => last_start + LAST_VERSE_FALLBACK_SECONDS,
    };
    // Slides change a little before their verse is sung (see `slide_starts`); the last verse still ends at `end`
    let mut shown = crate::video::slide_starts(verses);
    if starts[0] >= MIN_TITLE_SECONDS {
        shown[0] = shown[0].max(MIN_TITLE_SECONDS);
    }
    let mut durations: Vec<f64> = shown
        .iter()
        .zip(shown.iter().skip(1).chain(std::iter::once(&end)))
        .map(|(a, b)| (b - a).max(0.0))
        .collect();
    if starts[0] >= MIN_TITLE_SECONDS {
        return Some(SlidePlan {
            title: shown[0],
            verses: durations,
            audio_on_title: true,
            verse_appears: shown,
        });
    }
    // The first verse slide carries the audio, which starts at 0 of the song, so it also covers the time before its start
    durations[0] += shown[0];
    // ...so that slide appears at second 0 of the audio
    let mut appears = shown;
    appears[0] = 0.0;
    Some(SlidePlan {
        title: LEAD_IN_SECONDS,
        verses: durations,
        audio_on_title: false,
        verse_appears: appears,
    })
}

fn auto_advance(seconds: f64) -> String {
    format!(
        r#"<p:transition advTm="{}"/>"#,
        1.max(py::round_int(seconds * 1000.0))
    )
}

/// Word-by-word coloring of a verse slide, see `word_fill.rs`: the lyrics are one small box per word and each sung part
/// is covered by colored copies of itself, each showing a little more of it and appearing at its time. Appearing is
/// instant, so the edge of the color is sharp and crosses the word steadily, like the video's, and it never touches
/// the next word early (PowerPoint's "Wipe" has a soft edge several words wide, which is why it is not used).
struct WordAnim {
    /// (shape id, milliseconds after the slide appears) of every shape that appears at some moment
    appear: Vec<(u32, i64)>,
    /// ...and of every shape that disappears (shapes with no appearing are there from the start)
    exit: Vec<(u32, i64)>,
}

/// Seconds of a word's time between one colored copy and the next, and the most copies a verse may have (past that
/// the steps are made longer): a copy is a small box, about 1 KB of XML.
const STEP_SECONDS: f64 = 0.08;
const MAX_STEPS_PER_VERSE: usize = 250;

/// The text fill of a colored copy: the first `progress` (0 to 1) of the text, from the right edge if `rtl`, in
/// `color`, and nothing after it. A gradient with two stops at one place is a sharp edge there, and a text gradient
/// spans the text of the box it is in (the box of one word), so `progress` is the fraction of the word. Everything
/// colored is a plain fill.
fn part_fill(color: &str, progress: f64, rtl: bool) -> String {
    let c = hex(color);
    let solid = format!(r#"<a:srgbClr val="{c}"/>"#);
    if progress >= 1.0 {
        return format!("<a:solidFill>{solid}</a:solidFill>");
    }
    let clear = format!(r#"<a:srgbClr val="{c}"><a:alpha val="0"/></a:srgbClr>"#);
    // The side that is colored first, and the one that is not
    let (on, off, edge) = if rtl {
        (&clear, &solid, 1.0 - progress)
    } else {
        (&solid, &clear, progress)
    };
    let edge = py::round_int(edge.clamp(0.0, 1.0) * 100000.0);
    format!(
        r#"<a:gradFill flip="none" rotWithShape="1"><a:gsLst><a:gs pos="0">{on}</a:gs><a:gs pos="{edge}">{on}</a:gs><a:gs pos="{edge}">{off}</a:gs><a:gs pos="100000">{off}</a:gs></a:gsLst><a:lin ang="0" scaled="0"/></a:gradFill>"#
    )
}

/// A one-line paragraph of colored text: centered, right to left if the line it is of is.
fn part_paragraph(
    text: &str,
    size_pt: f64,
    fill: &str,
    rtl_paragraph: bool,
) -> Result<String, String> {
    Ok(format!(
        r#"<a:p><a:pPr algn="ctr"{rtl}/><a:r><a:rPr sz="{sz}" b="1">{fill}<a:latin typeface="Arial"/></a:rPr><a:t>{text}</a:t></a:r></a:p>"#,
        rtl = if rtl_paragraph { r#" rtl="1""# } else { "" },
        sz = font_sz(size_pt)?,
        text = xml_text(text),
    ))
}

/// The box (inches) of the stretch `left..right` (from the left edge of the lyrics box) of line `line` of `lines`:
/// lines stand one below the other, centered in the lyrics box.
fn word_rect(
    left: f64,
    right: f64,
    line: usize,
    lines: usize,
    size_pt: f64,
) -> (f64, f64, f64, f64) {
    let pitch = size_pt / 72.0 * crate::word_fill::LINE_HEIGHT_EM * VERSE_LINE_SPACING;
    let middle =
        VERSE_BOX.1 + VERSE_BOX.3 / 2.0 + (line as f64 - (lines as f64 - 1.0) / 2.0) * pitch;
    (
        VERSE_BOX.0 + left,
        middle - pitch / 2.0,
        (right - left).max(0.05),
        pitch,
    )
}

/// Timing tree of a slide, or None if it has neither audio nor word animation. Everything starts by itself when the
/// slide appears: the audio plays from its start (the media node spans `across_slides` slides) and each reveal's
/// box appears after its own delay.
fn slide_timing(audio: Option<(u32, usize)>, words: Option<&WordAnim>) -> Option<String> {
    if audio.is_none() && words.is_none() {
        return None;
    }
    let mut id = 4; // ids 1-4 are the fixed containers below
    let mut next = || {
        id += 1;
        id
    };
    let mut effects = String::new();
    if let Some((shape, _)) = audio {
        effects.push_str(&format!(
            r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="afterEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
            a = next(),
            b = next(),
            shape = shape
        ));
    }
    if let Some(w) = words {
        // An entrance ("Appear") shows a shape that was hidden, an exit ("Disappear") hides it again
        let each = [("entr", "visible", &w.appear), ("exit", "hidden", &w.exit)];
        for (class, visibility, shapes) in each {
            for &(shape, delay) in shapes {
                effects.push_str(&format!(
                    r#"<p:par><p:cTn id="{a}" presetID="1" presetClass="{class}" presetSubtype="0" fill="hold" nodeType="withEffect"><p:stCondLst><p:cond delay="{delay}"/></p:stCondLst><p:childTnLst><p:set><p:cBhvr><p:cTn id="{b}" dur="1" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl><p:attrNameLst><p:attrName>style.visibility</p:attrName></p:attrNameLst></p:cBhvr><p:to><p:strVal val="{visibility}"/></p:to></p:set></p:childTnLst></p:cTn></p:par>"#,
                    a = next(),
                    b = next(),
                ));
            }
        }
    }
    let media = audio.map_or(String::new(), |(shape, n)| {
        format!(
            r#"<p:audio><p:cMediaNode vol="100000" numSld="{n}" showWhenStopped="0"><p:cTn id="{id}" fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst><p:endCondLst><p:cond evt="onStopAudio" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:endCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cMediaNode></p:audio>"#,
            id = next(),
            shape = shape,
            n = n
        )
    });
    let builds = String::new();
    Some(timing_xml(&effects, &media, &builds))
}

/// The timing tree around a slide's effects: they start by themselves when the slide appears.
fn timing_xml(effects: &str, media: &str, builds: &str) -> String {
    format!(
        r#"<p:timing><p:tnLst><p:par><p:cTn id="1" dur="indefinite" restart="never" nodeType="tmRoot"><p:childTnLst><p:seq concurrent="1" nextAc="seek"><p:cTn id="2" dur="indefinite" nodeType="mainSeq"><p:childTnLst><p:par><p:cTn id="3" fill="hold"><p:stCondLst><p:cond delay="indefinite"/><p:cond evt="onBegin" delay="0"><p:tn val="2"/></p:cond></p:stCondLst><p:childTnLst><p:par><p:cTn id="4" fill="hold"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst>{effects}</p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn></p:par></p:childTnLst></p:cTn><p:prevCondLst><p:cond evt="onPrev" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:prevCondLst><p:nextCondLst><p:cond evt="onNext" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:nextCondLst></p:seq>{media}</p:childTnLst></p:cTn></p:par></p:tnLst>{builds}</p:timing>"#
    )
}

/// Timing of a slide holding a video that plays from its start as soon as the slide appears.
fn video_timing(shape: u32, seconds: f64) -> String {
    let effects = format!(
        r#"<p:par><p:cTn id="5" presetID="1" presetClass="mediacall" presetSubtype="0" fill="hold" nodeType="afterEffect"><p:stCondLst><p:cond delay="0"/></p:stCondLst><p:childTnLst><p:cmd type="call" cmd="playFrom(0.0)"><p:cBhvr><p:cTn id="6" dur="{ms}" fill="hold"/><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cBhvr></p:cmd></p:childTnLst></p:cTn></p:par>"#,
        ms = py::round_int(seconds * 1000.0).max(1),
        shape = shape
    );
    let media = format!(
        r#"<p:video><p:cMediaNode vol="100000" showWhenStopped="0"><p:cTn id="7" fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst><p:endCondLst><p:cond evt="onStopAudio" delay="0"><p:tgtEl><p:sldTgt/></p:tgtEl></p:cond></p:endCondLst></p:cTn><p:tgtEl><p:spTgt spid="{shape}"/></p:tgtEl></p:cMediaNode></p:video>"#,
        shape = shape
    );
    timing_xml(&effects, &media, "")
}

/// The media file parts of the package: partname -> bytes and content type
struct Media {
    name: String,
    content_type: Option<&'static str>,
    data: Vec<u8>,
}

/// Like python-pptx's next_partname: the first free /ppt/media/audioN<ext>
fn free_audio_name(media: &[Media], ext: &str) -> String {
    let mut n = 1;
    loop {
        let candidate = format!("audio{}{}", n, ext);
        if !media.iter().any(|m| m.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Embed the audio in the slide, set to start automatically and keep playing across the next slides.
fn embed_audio(slide: &mut SlideXml, audio_name: &str, across_slides: usize) {
    let audio_rid = slide.rel(RT_AUDIO, &format!("../media/{}", audio_name));
    let media_rid = slide.rel(RT_MEDIA, &format!("../media/{}", audio_name));
    let image_rid = slide.rel(RT_IMAGE, "../media/image1.png");
    let id = slide.next_id;
    slide.next_id += 1;
    slide.shapes.push_str(&format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Song audio" descr="image.png"><a:hlinkClick r:id="" action="ppaction://media"/></p:cNvPr><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr><a:audioFile r:link="{a}"/><p:extLst><p:ext uri="{{DAA4B4D4-6D71-4841-9C94-3DE7FCFB9230}}"><p14:media xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" r:embed="{m}"/></p:ext></p:extLst></p:nvPr></p:nvPicPr><p:blipFill><a:blip r:embed="{i}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="91440" y="91440"/><a:ext cx="274320" cy="274320"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
        id = id,
        a = audio_rid,
        m = media_rid,
        i = image_rid
    ));
    slide.audio = Some((id, across_slides));
}

/// Put the video on the slide, as large as fits, set to play by itself when the slide appears.
fn embed_video(
    slide: &mut SlideXml,
    video_name: &str,
    poster_name: &str,
    (width, height): (u32, u32),
    seconds: f64,
) {
    let video_rid = slide.rel(RT_VIDEO, &format!("../media/{}", video_name));
    let media_rid = slide.rel(RT_MEDIA, &format!("../media/{}", video_name));
    let image_rid = slide.rel(RT_IMAGE, &format!("../media/{}", poster_name));
    // Fit the slide, centred (an HD video fills it)
    let scale =
        (SLIDE_WIDTH as f64 / width.max(1) as f64).min(SLIDE_HEIGHT as f64 / height.max(1) as f64);
    let (cx, cy) = (
        (width as f64 * scale) as i64,
        (height as f64 * scale) as i64,
    );
    let (x, y) = ((SLIDE_WIDTH - cx) / 2, (SLIDE_HEIGHT - cy) / 2);
    let id = slide.next_id;
    slide.next_id += 1;
    slide.shapes.push_str(&format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="Karaoke video" descr="poster.png"><a:hlinkClick r:id="" action="ppaction://media"/></p:cNvPr><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr><a:videoFile r:link="{v}"/><p:extLst><p:ext uri="{{DAA4B4D4-6D71-4841-9C94-3DE7FCFB9230}}"><p14:media xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" r:embed="{m}"/></p:ext></p:extLst></p:nvPr></p:nvPicPr><p:blipFill><a:blip r:embed="{i}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
        id = id,
        v = video_rid,
        m = media_rid,
        i = image_rid,
        x = x,
        y = y,
        cx = cx,
        cy = cy
    ));
    slide.video = Some((id, seconds));
}

/// An imported karaoke video as it is: its title slide, then a slide with the video, which starts by itself and moves on to
/// the next song when it ends. Returns the slides.
fn video_song_slides(
    song: &Song,
    video: &Path,
    theme: &Theme,
    title: &str,
    wait_for_click: bool,
    media: &mut Vec<Media>,
) -> Result<Vec<SlideXml>, String> {
    let info = crate::h264::probe(video).map_err(|e| format!("{}: {}", song_title(song), e))?;
    let data = std::fs::read(video).map_err(|e| e.to_string())?;
    let poster = crate::h264::poster_png(video, (info.duration * 0.1).min(10.0))?;
    let next = |prefix: &str, ext: &str, media: &[Media]| -> String {
        (1..)
            .map(|n| format!("{}{}{}", prefix, n, ext))
            .find(|c| !media.iter().any(|m| &m.name == c))
            .unwrap_or_default()
    };
    let video_name = next("video", ".mp4", media);
    media.push(Media {
        name: video_name.clone(),
        content_type: Some("video/mp4"),
        data,
    });
    let poster_name = next("poster", ".png", media);
    media.push(Media {
        name: poster_name.clone(),
        content_type: Some("image/png"),
        data: poster,
    });

    let sizes = song_font_sizes(song);
    let mut intro = title_slide(song, theme, &sizes, title, None)?;
    // Waits for a click, or moves on by itself after a few seconds
    if !wait_for_click {
        intro.transition = Some(auto_advance(LEAD_IN_SECONDS));
    }
    let mut show = SlideXml::new();
    show.rect(0, 0, SLIDE_WIDTH, SLIDE_HEIGHT, "#000000");
    embed_video(
        &mut show,
        &video_name,
        &poster_name,
        (info.width, info.height),
        info.duration,
    );
    // The next song follows by itself a moment after the video ends
    show.transition = Some(auto_advance(info.duration + 1.0));
    Ok(vec![intro, show])
}

fn content_type_for(ext: &str) -> Option<&'static str> {
    AUDIO_CONTENT_TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, ct)| *ct)
}

/// The audio as PowerPoint can play it: the file itself, or an MP3 copy. None if it can't be converted.
fn powerpoint_audio(audio_path: &Path) -> Option<(String, Vec<u8>)> {
    let ext = audio_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if content_type_for(&ext).is_some() {
        return std::fs::read(audio_path).ok().map(|d| (ext, d));
    }
    match audio::convert_to_mp3(audio_path, 192) {
        Ok(data) => Some((".mp3".into(), data)),
        Err(e) => {
            crate::log::warn(&format!(
                "Audio for the deck could not be converted to MP3: {}",
                e
            ));
            None
        }
    }
}

fn audio_duration(song: &Song, audio_path: &Path) -> f64 {
    let probed = audio::probe_duration(audio_path);
    if probed != 0.0 {
        return probed;
    }
    song.duration.filter(|d| *d != 0.0).unwrap_or(0.0)
}

/// The media part holding a song's background picture (added to the package the first time it is needed), or None for a
/// song with a plain background.
fn song_background(
    song: &Song,
    theme: &Theme,
    known: &mut Vec<(String, String)>,
    media: &mut Vec<Media>,
) -> Result<Option<String>, String> {
    let Some(key) = background::cache_key(song, theme) else {
        return Ok(None);
    };
    if let Some((_, name)) = known.iter().find(|(k, _)| *k == key) {
        return Ok(Some(name.clone()));
    }
    let Some(image) = background::render(song, theme) else {
        return Ok(None);
    };
    let name = format!("background{}.png", known.len() + 1);
    media.push(Media {
        name: name.clone(),
        content_type: Some("image/png"),
        data: background::to_png(&image.rgb)?,
    });
    known.push((key, name.clone()));
    Ok(Some(name))
}

/// Generate a 16:9 widescreen deck for a setlist or song; returns its path.
/// With `wait_for_click`, each song with audio stays on its title slide until the presenter clicks; the audio and the
/// timed slides then start from that click.
/// With `word_animation`, the verses of a timed song with audio color their words in as they are sung (only verses with
/// word timing, like the video).
pub fn generate_presentation(
    songs: &[Song],
    title: &str,
    filename_prefix: &str,
    theme: Option<&Dict>,
    wait_for_click: bool,
    word_animation: bool,
) -> Result<PathBuf, String> {
    let base_theme = resolve_theme(theme);
    let dir = &paths().presentations;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;

    let mut slides: Vec<SlideXml> = Vec::new();
    let mut media: Vec<Media> = Vec::new();
    let mut icon_used = false;
    let mut backgrounds: Vec<(String, String)> = Vec::new(); // (picture key, media part name), one entry per distinct picture

    for song in songs {
        let theme = base_theme.for_song(song);
        if let Some(video) = song.imported_video_path() {
            slides.extend(video_song_slides(
                song,
                &video,
                &theme,
                title,
                wait_for_click,
                &mut media,
            )?);
            continue;
        }
        let verses = &song.verses;
        let sizes = song_font_sizes(song);
        let bg = song_background(song, &theme, &mut backgrounds, &mut media)?;
        let bg = bg.as_deref();
        // A song with word animation (and audio to time it by) is one slide, see `song_slide`
        let single = if word_animation {
            song.audio_file().and_then(|path| {
                let (ext, data) = powerpoint_audio(&path)?;
                let plan = slide_durations(song, audio_duration(song, &path))?;
                Some((ext, data, plan))
            })
        } else {
            None
        };
        if let Some((ext, data, plan)) = single {
            // The title is a slide of its own when the presenter clicks to start, or when the audio only starts later
            if wait_for_click || !plan.audio_on_title {
                let mut t = title_slide(song, &theme, &sizes, title, bg)?;
                if !wait_for_click {
                    t.transition = Some(auto_advance(plan.title));
                }
                slides.push(t);
            }
            let mut slide = song_slide(song, &theme, &sizes, title, bg, &plan)?;
            let end = plan.verse_appears.last().copied().unwrap_or(0.0)
                + plan.verses.last().copied().unwrap_or(0.0);
            slide.transition = Some(auto_advance(end));
            let name = free_audio_name(&media, &ext);
            embed_audio(&mut slide, &name, 1);
            media.push(Media {
                name,
                content_type: content_type_for(&ext),
                data,
            });
            icon_used = true;
            slides.push(slide);
            continue;
        }
        let first = slides.len();
        slides.push(title_slide(song, &theme, &sizes, title, bg)?);
        for (i, verse) in verses.iter().enumerate() {
            slides.push(verse_slide(
                song,
                verse,
                i + 1,
                verses.len(),
                &theme,
                &sizes,
                bg,
            )?);
        }
        let mut count = slides.len() - first;

        let Some(audio_path) = song.audio_file() else {
            continue;
        };
        let Some((ext, data)) = powerpoint_audio(&audio_path) else {
            continue;
        };
        let plan = slide_durations(song, audio_duration(song, &audio_path));
        // Seconds each slide of the song is shown (None: until the presenter clicks)
        let mut durations: Option<Vec<Option<f64>>> = plan.as_ref().map(|p| {
            std::iter::once(p.title)
                .chain(p.verses.iter().copied())
                .map(Some)
                .collect()
        });
        let mut audio_slide = if plan.as_ref().is_some_and(|p| !p.audio_on_title) && count > 1 {
            1
        } else {
            0
        };
        if wait_for_click {
            // The first title slide waits for a click; the audio starts on the slide after it
            if plan.as_ref().is_some_and(|p| p.audio_on_title) {
                // An identical copy of the title carries the audio and the intro time, so nothing changes on screen
                slides.insert(first + 1, title_slide(song, &theme, &sizes, title, bg)?);
                count += 1;
                if let Some(d) = durations.as_mut() {
                    d.insert(0, None);
                }
                audio_slide = 1;
            } else if plan.is_some() {
                if let Some(d) = durations.as_mut() {
                    d[0] = None;
                }
            } else if count > 1 {
                audio_slide = 1;
            }
        }
        if let Some(durations) = &durations {
            for (slide, secs) in slides[first..].iter_mut().zip(durations) {
                if let Some(secs) = secs {
                    slide.transition = Some(auto_advance(*secs));
                }
            }
        }
        let name = free_audio_name(&media, &ext);
        embed_audio(&mut slides[first + audio_slide], &name, count - audio_slide);
        media.push(Media {
            name,
            content_type: content_type_for(&ext),
            data,
        });
        icon_used = true;
    }

    let timestamp = py::time_now() as i64;
    let out_path = dir.join(format!(
        "{}_{}.pptx",
        py::clean_prefix(filename_prefix),
        timestamp
    ));
    write_package(&out_path, &slides, &media, icon_used)?;
    Ok(out_path)
}

fn content_types_xml(slide_count: usize, media: &[Media], icon_used: bool) -> String {
    let mut defaults: Vec<(&str, &str)> = vec![
        (
            "bin",
            "application/vnd.openxmlformats-officedocument.presentationml.printerSettings",
        ),
        ("jpeg", "image/jpeg"),
        (
            "rels",
            "application/vnd.openxmlformats-package.relationships+xml",
        ),
        ("xml", "application/xml"),
    ];
    if icon_used {
        defaults.push(("png", "image/png"));
    }
    defaults.sort();
    let mut overrides: Vec<(String, String)> = STATIC_OVERRIDES
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    for i in 1..=slide_count {
        overrides.push((format!("/ppt/slides/slide{}.xml", i), CT_SLIDE.into()));
    }
    for m in media {
        overrides.push((
            format!("/ppt/media/{}", m.name),
            m.content_type.unwrap_or("application/octet-stream").into(),
        ));
    }
    overrides.sort();
    let mut xml = format!(
        r#"{}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#,
        XML_DECL
    );
    for (ext, ct) in defaults {
        xml.push_str(&format!(
            r#"<Default Extension="{}" ContentType="{}"/>"#,
            ext, ct
        ));
    }
    for (part, ct) in overrides {
        xml.push_str(&format!(
            r#"<Override PartName="{}" ContentType="{}"/>"#,
            xml_attr(&part),
            ct
        ));
    }
    xml.push_str("</Types>");
    xml
}

fn write_package(
    out_path: &Path,
    slides: &[SlideXml],
    media: &[Media],
    icon_used: bool,
) -> Result<(), String> {
    let file = std::fs::File::create(out_path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    // Videos and sound are compressed already: storing them saves minutes on a big deck and costs nothing in size
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut put = |name: &str, data: &[u8]| -> Result<(), String> {
        let compressed =
            !(name.ends_with(".mp4") || name.ends_with(".mp3") || name.ends_with(".m4a"));
        zip.start_file(name, if compressed { options } else { stored })
            .map_err(|e| e.to_string())?;
        zip.write_all(data).map_err(|e| e.to_string())
    };

    // Same order python-pptx wrote the parts in
    put(
        "[Content_Types].xml",
        content_types_xml(slides.len(), media, icon_used).as_bytes(),
    )?;
    put(PKG_RELS.0, PKG_RELS.1)?;
    for (name, data) in HEAD_PARTS {
        put(name, data)?;
    }
    let ids: String = (0..slides.len())
        .map(|i| format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + i, 7 + i))
        .collect();
    put(
        "ppt/presentation.xml",
        PRESENTATION_XML.replace("{SLIDE_IDS}", &ids).as_bytes(),
    )?;
    let mut rels = String::from(concat!(
        r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>"#,
        r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/printerSettings" Target="printerSettings/printerSettings1.bin"/>"#,
        r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/presProps" Target="presProps.xml"/>"#,
        r#"<Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/viewProps" Target="viewProps.xml"/>"#,
        r#"<Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>"#,
        r#"<Relationship Id="rId6" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles" Target="tableStyles.xml"/>"#
    ));
    for i in 0..slides.len() {
        rels.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="{}" Target="slides/slide{}.xml"/>"#,
            7 + i,
            RT_SLIDE,
            i + 1
        ));
    }
    put(
        "ppt/_rels/presentation.xml.rels",
        format!(
            r#"{}<Relationships xmlns="{}">{}</Relationships>"#,
            XML_DECL, REL_NS, rels
        )
        .as_bytes(),
    )?;
    for (name, data) in TEMPLATE_PARTS {
        put(name, data)?;
    }
    let mut written: Vec<String> = Vec::new();
    for (i, slide) in slides.iter().enumerate() {
        put(
            &format!("ppt/slides/slide{}.xml", i + 1),
            slide.xml().as_bytes(),
        )?;
        put(
            &format!("ppt/slides/_rels/slide{}.xml.rels", i + 1),
            slide.rels_xml().as_bytes(),
        )?;
        // Media parts follow the first slide that refers to them
        for (_, target) in slide.rels.iter().skip(1) {
            let name = target.trim_start_matches("../media/").to_string();
            if written.contains(&name) {
                continue;
            }
            if name == "image1.png" {
                put("ppt/media/image1.png", ICON_PNG)?;
            } else if let Some(m) = media.iter().find(|m| m.name == name) {
                put(&format!("ppt/media/{}", m.name), &m.data)?;
            }
            written.push(name);
        }
    }
    put(THUMBNAIL.0, THUMBNAIL.1)?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_background_is_a_highlight_on_the_runs_only() {
        let mut para = Para {
            text: "Hello",
            size_pt: 40.0,
            bold: true,
            color: "#FFFFFF",
            highlight: None,
            space_before_pt: None,
            line_spacing: None,
        };
        assert!(!paragraph(&para).unwrap().contains("highlight"));
        para.highlight = Some("#1E3A8A");
        let xml = paragraph(&para).unwrap();
        assert!(xml.contains(r#"<a:r><a:rPr sz="4000" b="1"><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill><a:highlight><a:srgbClr val="1E3A8A"/></a:highlight>"#));
    }

    #[test]
    fn a_colored_copy_has_a_sharp_edge_at_the_part_that_is_sung() {
        // Left to right: the first 40 % in color, the rest nothing, with two stops at 40 % (a sharp edge)
        let f = part_fill("#D81B60", 0.4, false);
        assert!(f.contains(r#"<a:gs pos="0"><a:srgbClr val="D81B60"/></a:gs><a:gs pos="40000"><a:srgbClr val="D81B60"/></a:gs><a:gs pos="40000"><a:srgbClr val="D81B60"><a:alpha val="0"/></a:srgbClr></a:gs><a:gs pos="100000"><a:srgbClr val="D81B60"><a:alpha val="0"/></a:srgbClr></a:gs>"#));
        assert!(f.contains(r#"<a:lin ang="0" scaled="0"/>"#));
        // Right to left: the right 40 %, so nothing up to 60 %
        let f = part_fill("#D81B60", 0.4, true);
        assert!(f.contains(r#"<a:gs pos="0"><a:srgbClr val="D81B60"><a:alpha val="0"/></a:srgbClr></a:gs><a:gs pos="60000"><a:srgbClr val="D81B60"><a:alpha val="0"/></a:srgbClr></a:gs><a:gs pos="60000"><a:srgbClr val="D81B60"/></a:gs><a:gs pos="100000"><a:srgbClr val="D81B60"/></a:gs>"#));
        // All of it is a plain fill, either way
        for rtl in [false, true] {
            assert_eq!(
                part_fill("#D81B60", 1.0, rtl),
                r#"<a:solidFill><a:srgbClr val="D81B60"/></a:solidFill>"#
            );
        }
        // The paragraph holds the text once, right to left only for a right to left line
        let p = part_paragraph("a<b", 40.0, &part_fill("#D81B60", 1.0, false), true).unwrap();
        assert!(p.contains(r#"<a:pPr algn="ctr" rtl="1"/>"#) && p.contains("<a:t>a&lt;b</a:t>"));
        assert!(!part_paragraph("ab", 40.0, "", false)
            .unwrap()
            .contains("rtl"));
    }

    #[test]
    fn word_boxes_stand_where_their_line_is() {
        // One line: centered vertically in the lyrics box, the height of a line, as wide as the stretch it covers
        let (x, y, w, h) = word_rect(2.0, 3.5, 0, 1, 40.0);
        assert_eq!((x, w), (VERSE_BOX.0 + 2.0, 1.5));
        assert!((y + h / 2.0 - (VERSE_BOX.1 + VERSE_BOX.3 / 2.0)).abs() < 1e-9);
        // Three lines: the middle one is centered, the others a line away, one above and one below
        let mid = word_rect(0.0, 1.0, 1, 3, 40.0);
        let (top, bottom) = (
            word_rect(0.0, 1.0, 0, 3, 40.0),
            word_rect(0.0, 1.0, 2, 3, 40.0),
        );
        assert!((mid.1 + mid.3 / 2.0 - (VERSE_BOX.1 + VERSE_BOX.3 / 2.0)).abs() < 1e-9);
        assert!((mid.1 - top.1 - top.3).abs() < 1e-9 && (bottom.1 - mid.1 - mid.3).abs() < 1e-9);
    }

    fn timed_song() -> Song {
        let line = |text: &str, t0: f64| {
            let words: Vec<serde_json::Value> = text
                .split(' ')
                .enumerate()
                .map(|(i, w)| {
                    let a = t0 + 0.5 * i as f64;
                    serde_json::json!({"text": w, "start_time": a, "end_time": a + 0.4})
                })
                .collect();
            let end = t0 + 0.5 * words.len() as f64 - 0.1;
            serde_json::json!({"text": text, "start_time": t0, "end_time": end, "words": words})
        };
        let verse = |text: &str, t0: f64| {
            serde_json::json!({"text": text, "start_time": t0, "end_time": t0 + 5.0,
                "lines": [line(text, t0)]})
        };
        Song::from_value(serde_json::json!({
            "title": "Demo", "artist": "Someone",
            "verses": [
                verse("one two three", 10.0),
                verse("שלום עולם", 30.0),
                // Not timed word by word: the verse is shown as an ordinary lyrics box
                {"text": "plain words here", "start_time": 50.0, "end_time": 55.0}
            ]
        }))
    }

    #[test]
    fn a_song_is_one_slide_timed_like_its_audio() {
        let song = timed_song();
        let plan = slide_durations(&song, 70.0).unwrap();
        assert!(plan.audio_on_title);
        let theme = resolve_theme(None).for_song(&song);
        let sizes = song_font_sizes(&song);
        let slide = song_slide(&song, &theme, &sizes, "Show", None, &plan).unwrap();
        let anim = slide.words.as_ref().unwrap();
        let ms = |t: f64| py::round_int(t * 1000.0);
        let (first, second, third) = (
            plan.verse_appears[0],
            plan.verse_appears[1],
            plan.verse_appears[2],
        );
        assert!(first > 0.0 && first < second && second < third);
        // Every verse has its header, and they all are on this one slide
        assert_eq!(slide.shapes.matches("Verse 1 of 3").count(), 1);
        assert_eq!(slide.shapes.matches("Verse 3 of 3").count(), 1);
        assert!(
            slide.shapes.contains("<a:t>plain words here</a:t>")
                || slide.shapes.contains("plain words here")
        );
        // The title is there from the start and goes when the first verse comes
        let exits_at = |t: i64| anim.exit.iter().filter(|e| e.1 == t).count();
        assert_eq!(exits_at(ms(first)), 2, "title line and title box");
        // Verse 1's shapes (header, 3 plain words, its colored copies) go when verse 2 comes
        let gone_for_verse_2 = exits_at(ms(second));
        assert!(gone_for_verse_2 >= 1 + 3 + 3, "{gone_for_verse_2}");
        // The last verse stays to the end of the slide: nothing of it exits
        assert_eq!(exits_at(ms(third)), anim.exit.len() - 2 - gone_for_verse_2);
        let last_shapes: std::collections::HashSet<u32> = anim
            .appear
            .iter()
            .filter(|a| a.1 >= ms(third))
            .map(|a| a.0)
            .collect();
        assert!(anim.exit.iter().all(|e| !last_shapes.contains(&e.0)));
        // Colored copies appear while their verse is sung, never before it comes
        let copies = anim.appear.iter().filter(|a| a.1 > ms(first)).count();
        assert!(copies > 6);
        assert!(anim.appear.iter().all(|a| a.1 >= 0));
        // The tree plays the audio from the start of the slide and holds entrances and exits
        let xml = slide_timing(Some((9, 1)), slide.words.as_ref()).unwrap();
        assert!(xml.contains(r#"cmd="playFrom(0.0)""#) && xml.contains(r#"numSld="1""#));
        assert!(
            xml.contains(r#"presetClass="exit""#) && xml.contains(r#"<p:strVal val="hidden"/>"#)
        );
    }

    #[test]
    fn the_copies_of_a_verse_are_few_enough() {
        let song = timed_song();
        let verse = &song.verses[0];
        let words = crate::word_fill::plan_verse(verse, 40.0, VERSE_BOX.2).unwrap();
        let steps = crate::word_fill::steps(&words.parts, STEP_SECONDS, MAX_STEPS_PER_VERSE);
        // 0.4 s words in steps of 0.08 s: 5 copies a word
        assert_eq!(steps.len(), 3 * 5);
        assert!(steps.len() <= MAX_STEPS_PER_VERSE);
    }

    #[test]
    fn word_boxes_have_no_insets_and_no_wrapping() {
        let mut s = SlideXml::new();
        let word = s.word_box((1.0, 2.0, 1.5, 0.8), "<a:p/>");
        assert!(s
            .shapes
            .contains(&format!(r#"<p:cNvPr id="{word}" name="Word "#)));
        assert!(s
            .shapes
            .contains(r#"wrap="none" lIns="0" tIns="0" rIns="0" bIns="0""#));
    }

    #[test]
    fn timing_tree_holds_the_audio_and_the_word_effects() {
        let anim = WordAnim {
            appear: vec![(7, 0), (8, 3500)],
            exit: vec![(7, 9000)],
        };
        let both = slide_timing(Some((5, 4)), Some(&anim)).unwrap();
        assert!(both.contains(r#"cmd="playFrom(0.0)""#) && both.contains(r#"numSld="4""#));
        assert_eq!(
            both.matches(r#"presetID="1" presetClass="entr""#).count(),
            2
        );
        assert_eq!(
            both.matches(r#"presetID="1" presetClass="exit""#).count(),
            1
        );
        assert!(
            both.contains(r#"<p:cond delay="3500"/>"#) && both.contains(r#"<p:spTgt spid="8"/>"#)
        );
        assert!(both.contains(r#"<p:cond delay="9000"/>"#));
        assert!(!both.contains("charRg") && !both.contains("wipe"));
        // Every timing node has its own id
        let ids: Vec<&str> = both
            .split(r#"<p:cTn id=""#)
            .skip(1)
            .map(|r| r.split('"').next().unwrap())
            .collect();
        let mut sorted = ids.clone();
        sorted.sort_by_key(|i| i.parse::<u32>().unwrap());
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
        // Without words the tree is the audio-only one; without audio there is no media node
        let audio = slide_timing(Some((5, 4)), None).unwrap();
        assert!(
            audio.contains(r#"<p:cTn id="7" fill="hold" display="0">"#)
                && !audio.contains("entr")
                && !audio.contains("bldLst")
        );
        let words = slide_timing(None, Some(&anim)).unwrap();
        assert!(!words.contains("<p:audio>") && words.contains("entr"));
        assert!(slide_timing(None, None).is_none());
    }
}
