//! Compressed Rich Text Format (RTF) bodies (`docs/SPEC.md` section 4.11):
//! the decompression of MS-OXRTFCP, the HTML that MS-OXRTFEX hides in RTF,
//! and the text of any other RTF.
//!
//! The bytes are untrusted. Decompression gives at most eight bytes for one
//! read and never more than the stream declares or `MAX_BYTES`; the text is
//! read in one pass, with a bound on open groups, and nothing it links to or
//! holds is opened.

use std::sync::LazyLock;

use regex::Regex;

use super::body::{decode_codepage, percent_decoded};

/// The most bytes a stream is decompressed to.
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// The most groups open at once; RTF writers use a few dozen.
const MAX_GROUPS: usize = 4096;
/// The dictionary's first bytes (MS-OXRTFCP 2.1.2.1).
const DICTIONARY: &[u8; 207] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}\
{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New Roman\
Courier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

/// What a body holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rtf {
    /// The HTML it was made from.
    Html(String),
    /// Its text, and where its links point.
    Text { text: String, links: Vec<String> },
}

/// Reads a `PidTagRtfCompressed` value; `None` when it is damaged, is not
/// RTF or is larger than is read.
pub fn read(stream: &[u8]) -> Option<Rtf> {
    let rtf = decompress(stream)?;
    rtf.starts_with(b"{\\rtf")
        .then(|| Reader::new(&rtf).read())?
}

fn decompress(stream: &[u8]) -> Option<Vec<u8>> {
    let field = |at: usize| {
        let bytes = stream.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().expect("4 bytes")))
    };
    // The first size counts what follows it.
    let end = usize::try_from(field(0)?).ok()?.checked_add(4)?;
    let size = usize::try_from(field(4)?).ok()?;
    let body = stream.get(16..end)?;
    if size > MAX_BYTES {
        return None;
    }
    match &stream[8..12] {
        b"MELA" => return (body.len() == size).then(|| body.to_vec()),
        b"LZFu" if crc(body) == field(12)? => {}
        _ => return None,
    }
    let mut window = [0_u8; 4096];
    window[..DICTIONARY.len()].copy_from_slice(DICTIONARY);
    let mut at = DICTIONARY.len();
    let mut out = Vec::new();
    let mut put = |byte: u8, at: &mut usize, window: &mut [u8; 4096]| {
        window[*at] = byte;
        *at = (*at + 1) % window.len();
        out.push(byte);
        out.len() <= size
    };
    let mut bytes = body.iter().copied();
    // The end is a reference to the place written next, or the end of the
    // bytes; the size declared says whether all of it was there.
    'runs: while let Some(control) = bytes.next() {
        for bit in 0..8 {
            let Some(first) = bytes.next() else {
                break 'runs;
            };
            if control >> bit & 1 == 0 {
                if !put(first, &mut at, &mut window) {
                    return None;
                }
                continue;
            }
            let reference = u16::from_be_bytes([first, bytes.next()?]);
            let from = usize::from(reference >> 4);
            if from == at {
                break 'runs;
            }
            for step in 0..usize::from(reference & 0xF) + 2 {
                let byte = window[(from + step) % window.len()];
                if !put(byte, &mut at, &mut window) {
                    return None;
                }
            }
        }
    }
    (out.len() == size).then_some(out)
}

/// The checksum of MS-OXRTFCP 2.1.3.2: the usual CRC-32 polynomial, started
/// from zero and not inverted at the end.
fn crc(bytes: &[u8]) -> u32 {
    let table: [u32; 256] = std::array::from_fn(|index| {
        (0..8).fold(index as u32, |value, _| match value & 1 {
            0 => value >> 1,
            _ => value >> 1 ^ 0xEDB8_8320,
        })
    });
    bytes.iter().fold(0, |crc, byte| {
        table[usize::from(crc as u8 ^ byte)] ^ crc >> 8
    })
}

/// Where a group's text goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Body,
    /// An `\htmltag` group: HTML as it was.
    HtmlTag,
    /// A field's instruction, which holds a link's target.
    Instruction,
    FontTable,
    /// Not text, but it can hold some.
    Skipped,
    /// What is given again elsewhere.
    Repeated,
}

/// The state a group starts with and its end restores.
#[derive(Clone, Copy)]
struct Group {
    to: Destination,
    /// Under `\htmlrtf`: RTF that stands for HTML given elsewhere.
    not_html: bool,
    /// The characters after a `\u` that stand for it.
    fallback: usize,
    /// `\f`; `None` for the document's default font.
    font: Option<i32>,
    /// Where the Unicode form of an `\upr` group goes; the other form is
    /// left out.
    unicode: Destination,
    /// Text apart from the line it stands in, such as a footnote.
    apart: bool,
}

struct Reader<'a> {
    rtf: &'a [u8],
    at: usize,
    is_html: bool,
    group: Group,
    groups: Vec<Group>,
    /// The next control word may name a destination to ignore if unknown.
    optional: bool,
    /// Characters left to skip after a `\u`.
    skip: usize,
    /// Text not decoded yet, since a character can be of two bytes.
    pending: Vec<u8>,
    /// The first half of a character given as two `\u`.
    high: Option<u16>,
    /// The code page of the character set that the RTF names, `\ansi` when none.
    charset: u32,
    /// The code page of `\ansicpg`, which comes before that of the set.
    default_codepage: Option<u32>,
    default_font: i32,
    fonts: std::collections::HashMap<i32, Option<u32>>,
    /// The font that the font table is at.
    font: i32,
    /// Whether the RTF ends before what it declares.
    cut_short: bool,
    text: String,
    instruction: String,
    links: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(rtf: &'a [u8]) -> Self {
        let group = Group {
            to: Destination::Body,
            not_html: false,
            fallback: 1,
            font: None,
            unicode: Destination::Skipped,
            apart: false,
        };
        Self {
            rtf,
            at: 0,
            is_html: false,
            group,
            groups: Vec::new(),
            optional: false,
            skip: 0,
            pending: Vec::new(),
            high: None,
            charset: 1252,
            default_codepage: None,
            default_font: 0,
            fonts: std::collections::HashMap::new(),
            font: 0,
            cut_short: false,
            text: String::new(),
            instruction: String::new(),
            links: Vec::new(),
        }
    }

    fn read(mut self) -> Option<Rtf> {
        while let Some(&byte) = self.rtf.get(self.at) {
            self.at += 1;
            match byte {
                b'{' => {
                    self.flush_bytes();
                    self.skip = 0;
                    if self.groups.len() == MAX_GROUPS {
                        return None;
                    }
                    self.groups.push(self.group);
                }
                b'}' => {
                    self.flush_bytes();
                    self.skip = 0;
                    // What follows one too many is still text.
                    let Some(group) = self.groups.pop() else {
                        continue;
                    };
                    let ended = std::mem::replace(&mut self.group, group);
                    if ended.to == Destination::Instruction && group.to != ended.to {
                        self.link();
                    }
                    // The group around it can be one that is left out.
                    if ended.apart && !group.apart && ended.to == Destination::Body {
                        self.text.push(' ');
                    }
                    self.optional = false;
                }
                b'\\' => self.control(),
                b'\r' | b'\n' | 0 => {}
                _ => self.byte(byte),
            }
        }
        self.flush_bytes();
        if self.cut_short {
            return None;
        }
        Some(match self.is_html {
            true => Rtf::Html(self.text),
            false => Rtf::Text {
                text: self.text,
                links: self.links,
            },
        })
    }

    /// The control word or symbol after a backslash.
    fn control(&mut self) {
        let rest = &self.rtf[self.at..];
        let Some(&first) = rest.first() else {
            return;
        };
        if !first.is_ascii_alphabetic() {
            self.at += 1;
            if self.skip > 0 && !matches!(first, b'\'' | b'\\' | b'{' | b'}' | b'*') {
                self.skip -= 1;
                return;
            }
            match first {
                b'\'' => {
                    let hex = rest.get(1..3).and_then(|hex| std::str::from_utf8(hex).ok());
                    if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                        self.at += 2;
                        self.byte(byte);
                    }
                }
                b'\\' | b'{' | b'}' => self.byte(first),
                b'~' => self.push('\u{A0}'),
                b'_' => self.push('-'),
                b'*' => self.optional = true,
                b'\r' | b'\n' => self.push('\n'),
                _ => {}
            }
            return;
        }
        let letters = rest.iter().take_while(|byte| byte.is_ascii_alphabetic());
        let (word, rest) = rest.split_at(letters.count());
        let sign = usize::from(rest.first() == Some(&b'-'));
        let digits = rest[sign..].iter().take_while(|byte| byte.is_ascii_digit());
        let digits = digits.count();
        let number = match digits {
            0 => &[][..],
            _ => &rest[..sign + digits],
        };
        let space = usize::from(rest.get(number.len()) == Some(&b' '));
        self.at += word.len() + number.len() + space;
        let number = std::str::from_utf8(number).ok();
        self.word(word, number.and_then(|number| number.parse().ok()));
    }

    fn word(&mut self, word: &[u8], number: Option<i32>) {
        let optional = std::mem::take(&mut self.optional);
        if word == b"bin" {
            // Raw bytes, which can look like anything.
            let length = usize::try_from(number.unwrap_or(0)).unwrap_or(0);
            self.at = self.at.saturating_add(length);
            self.cut_short |= self.at > self.rtf.len();
            self.skip = self.skip.saturating_sub(1);
            return;
        }
        // `\htmlrtf0` counts for no character: without it the rest is lost.
        if word != b"u" && word != b"htmlrtf" && self.skip > 0 {
            self.skip -= 1;
            return;
        }
        self.flush_bytes();
        let to = match word {
            b"htmltag" => Some(Destination::HtmlTag),
            b"fldinst" => Some(Destination::Instruction),
            b"fonttbl" => Some(Destination::FontTable),
            b"colortbl" | b"stylesheet" | b"info" | b"pict" | b"object" | b"mhtmltag" => {
                Some(Destination::Skipped)
            }
            // Other forms of a table and of a drawing.
            b"nonesttables" | b"shprslt" => Some(Destination::Repeated),
            // An object as shown, and the text of a drawing.
            b"result" | b"shptxt" | b"dptxbxtext" if self.group.to == Destination::Skipped => {
                Some(Destination::Body)
            }
            // The same text twice, the second time in Unicode.
            b"upr" => {
                self.group.unicode = self.group.to;
                self.group.to = Destination::Skipped;
                return;
            }
            b"ud" => {
                self.group.to = self.group.unicode;
                return;
            }
            b"annotation" => None,
            _ if optional => Some(Destination::Skipped),
            _ => None,
        };
        if let Some(to) = to {
            // Nothing else in a group that is left out is shown.
            let shown = match self.group.to {
                Destination::Repeated => false,
                Destination::Skipped => to == Destination::Body,
                _ => true,
            };
            if shown {
                self.group.to = to;
            }
            if word == b"shptxt" || word == b"dptxbxtext" {
                self.apart();
            }
            return;
        }
        let header = self.group.to == Destination::Body;
        match word {
            b"fromhtml" if header => self.is_html = number != Some(0),
            b"htmlrtf" => self.group.not_html = number != Some(0),
            b"ansicpg" if header => {
                // 0 is the writer's own, which it does not name.
                let codepage = number.and_then(|number| u32::try_from(number).ok());
                let named = codepage.filter(|codepage| *codepage != 0);
                self.default_codepage = named.or(self.default_codepage);
            }
            b"mac" if header => self.charset = 10000,
            b"pc" if header => self.charset = 437,
            b"pca" if header => self.charset = 850,
            b"uc" => self.group.fallback = usize::try_from(number.unwrap_or(1)).unwrap_or(1),
            b"u" => self.unicode(number.unwrap_or(0)),
            b"f" => {
                let font = number.unwrap_or(0);
                if self.group.to == Destination::FontTable {
                    self.font = font;
                } else {
                    self.group.font = Some(font);
                }
            }
            b"fcharset" if self.group.to == Destination::FontTable => {
                // A code page that `\cpg` gives stands.
                let codepage = self.fonts.entry(self.font).or_default();
                *codepage = codepage.or(charset_codepage(number));
            }
            b"cpg" if self.group.to == Destination::FontTable => {
                let codepage = number.and_then(|number| u32::try_from(number).ok());
                let named = codepage.filter(|codepage| *codepage != 0);
                self.fonts.insert(self.font, named);
            }
            b"deff" if header => self.default_font = number.unwrap_or(0),
            b"plain" => self.group.font = None,
            b"par" | b"line" | b"sect" | b"page" | b"row" | b"nestrow" => self.push('\n'),
            b"tab" | b"cell" | b"nestcell" => self.push('\t'),
            b"footnote" | b"annotation" | b"header" | b"headerl" | b"headerr" | b"headerf"
            | b"footer" | b"footerl" | b"footerr" | b"footerf" => {
                self.apart();
            }
            b"emdash" => self.push('\u{2014}'),
            b"endash" => self.push('\u{2013}'),
            b"lquote" => self.push('\u{2018}'),
            b"rquote" => self.push('\u{2019}'),
            b"ldblquote" => self.push('\u{201C}'),
            b"rdblquote" => self.push('\u{201D}'),
            b"bullet" => self.push('\u{2022}'),
            b"emspace" | b"enspace" | b"qmspace" => self.push(' '),
            _ => {}
        }
    }

    /// A UTF-16 unit, written as a signed number.
    fn unicode(&mut self, number: i32) {
        self.skip = self.group.fallback;
        let unit = number as u16;
        let high = self.high.take();
        if self.target().is_none() {
            return;
        }
        if (0xD800..0xDC00).contains(&unit) {
            self.high = Some(unit);
            return;
        }
        let units = high.into_iter().chain([unit]);
        for unit in char::decode_utf16(units) {
            self.push(unit.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }

    /// Starts text that stands apart from the line it is in.
    fn apart(&mut self) {
        self.push(' ');
        self.group.apart = true;
    }

    fn byte(&mut self, byte: u8) {
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        self.pending.push(byte);
    }

    fn push(&mut self, character: char) {
        self.flush_bytes();
        if let Some(to) = self.target() {
            to.push(character);
        }
    }

    /// Where text goes now; `None` when it is left out.
    fn target(&mut self) -> Option<&mut String> {
        match self.group.to {
            Destination::HtmlTag | Destination::Body if self.group.not_html && self.is_html => None,
            Destination::HtmlTag if !self.is_html => None,
            Destination::HtmlTag | Destination::Body => Some(&mut self.text),
            Destination::Instruction => Some(&mut self.instruction),
            _ => None,
        }
    }

    fn flush_bytes(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.pending);
        let font = self.group.font.unwrap_or(self.default_font);
        let codepage = self.fonts.get(&font).copied().flatten();
        let codepage = codepage.or(self.default_codepage).or(Some(self.charset));
        if let Some(to) = self.target() {
            to.push_str(&decode_codepage(&bytes, codepage));
        }
        self.pending = bytes;
        self.pending.clear();
    }

    /// What a link's instruction gives, `HYPERLINK "address"`, and the text
    /// of its switches (`\o "tip"`), which a match may find too.
    fn link(&mut self) {
        let instruction = std::mem::take(&mut self.instruction);
        let (name, rest) = instruction.trim().split_at_checked(9).unwrap_or_default();
        if name.eq_ignore_ascii_case("HYPERLINK") {
            static SWITCH: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"(^|\s)\\[a-z]\b").expect("a valid pattern"));
            let rest = SWITCH.replace_all(rest, " ");
            self.links.push(percent_decoded(rest.trim()));
        }
    }
}

/// The code page of a font's character set (Docs: the RTF specification,
/// `\fcharset`); `None` for the document's own.
fn charset_codepage(charset: Option<i32>) -> Option<u32> {
    Some(match charset? {
        0 => 1252,
        77 => 10000,
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `rtf` as a stream of the uncompressed kind.
    fn stored(rtf: &str) -> Vec<u8> {
        let mut stream = (rtf.len() as u32 + 12).to_le_bytes().to_vec();
        stream.extend((rtf.len() as u32).to_le_bytes());
        stream.extend(b"MELA\0\0\0\0");
        stream.extend(rtf.as_bytes());
        stream
    }

    fn text(rtf: &str) -> String {
        match read(&stored(rtf)) {
            Some(Rtf::Text { text, .. }) => text,
            other => panic!("{other:?}"),
        }
    }

    fn html(rtf: &str) -> String {
        match read(&stored(rtf)) {
            Some(Rtf::Html(html)) => html,
            other => panic!("{other:?}"),
        }
    }

    /// The two examples of MS-OXRTFCP section 3 (Docs).
    #[test]
    fn the_documented_streams_decompress() {
        let simple = [
            0x2d, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00, 0x4c, 0x5a, 0x46, 0x75, 0xf1, 0xc5,
            0xc7, 0xa7, 0x03, 0x00, 0x0a, 0x00, 0x72, 0x63, 0x70, 0x67, 0x31, 0x32, 0x35, 0x42,
            0x32, 0x0a, 0xf3, 0x20, 0x68, 0x65, 0x6c, 0x09, 0x00, 0x20, 0x62, 0x77, 0x05, 0xb0,
            0x6c, 0x64, 0x7d, 0x0a, 0x80, 0x0f, 0xa0,
        ];
        assert_eq!(
            decompress(&simple).unwrap(),
            b"{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n"
        );
        let crossing = [
            0x1a, 0x00, 0x00, 0x00, 0x1c, 0x00, 0x00, 0x00, 0x4c, 0x5a, 0x46, 0x75, 0xe2, 0xd4,
            0x4b, 0x51, 0x41, 0x00, 0x04, 0x20, 0x57, 0x58, 0x59, 0x5a, 0x0d, 0x6e, 0x7d, 0x01,
            0x0e, 0xb0,
        ];
        assert_eq!(
            decompress(&crossing).unwrap(),
            b"{\\rtf1 WXYZWXYZWXYZWXYZWXYZ}"
        );
        // Any damage is caught, and none is read past.
        for at in 0..simple.len() {
            let mut bad = simple;
            bad[at] ^= 1;
            assert_eq!(read(&bad), None, "{at}");
            assert_eq!(read(&simple[..at]), None, "{at}");
        }
        let mut huge = stored("{\\rtf1 x}");
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read(&huge), None);
    }

    #[test]
    fn text_keeps_characters_and_leaves_out_what_is_not_shown() {
        let cases = [
            (
                r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\*\generator x;}\f0 One\par Two\tab 3}",
                "One\nTwo\t3",
            ),
            (
                r"{\rtf1\ansicpg1252 caf\'e9 \{a\\b\} \u8364?5 \'93q\'94}",
                "café {a\\b} €5 “q”",
            ),
            // The two character sets of DOS, and a code page named after one.
            (r"{\rtf1\pc caf\'82 \'9b}", "café ¢"),
            (r"{\rtf1\pca caf\'82 \'9b}", "café ø"),
            (r"{\rtf1\pca\ansicpg1252 caf\'e9}", "café"),
            (r"{\rtf1\ansicpg1252\pc caf\'e9}", "café"),
            (
                r"{\rtf1\pc{\fonttbl{\f1\cpg1252 A;}}{\*\x\deff1}caf\'82}",
                "café",
            ),
            (r"{\rtf1{\*\x\pc\ansicpg1251}caf\'e9}", "café"),
            (r"{\rtf1\uc2 \u8364 xy\u-10179??\u-8704\'3f\'3f!}", "€😀!"),
            (r"{\rtf1{\uc0\u233}t\u233 e\~x\_y}", "ét\u{e9}\u{a0}x-y"),
            // A two-byte character whose second byte is plain text.
            (
                r"{\rtf1{\fonttbl{\f1\fcharset128 A;}{\f2\fcharset204 B;}}\f1 \'83A\'83\'5c \f2 \'e4}",
                "アソ д",
            ),
            (
                r"{\rtf1 a{\pict\bin3 }}}}b{\object{\*\objdata 00}{\result c}}}",
                "abc",
            ),
            (
                r"{\rtf1 {\info{\title no}}{\stylesheet no{\s1 no;}}yes",
                "yes",
            ),
            (r"{\rtf1 end}} after", "end after"),
            // The font by default, and a font with a code page of its own.
            (
                r"{\rtf1\ansi\deff1{\fonttbl{\f1\fcharset204 A;}{\f2\cpg932 B;}}\'c4\f2 \'83A\plain \'e0}",
                "Дアа",
            ),
            // Text twice, the second time in Unicode.
            (r"{\rtf1 {\upr{?}{\*\ud{\u1044?}}}!}", "Д!"),
            (r"{\rtf1\uc1\u945\bin1 ?X}", "αX"),
            (r"{\rtf1\u-10179?{\u-8704?}}", "😀"),
            // Words that no space parts in the RTF.
            (
                r"{\rtf1 A\nestcell B{\nonesttables\par no}\nestrow order{\footnote note}next}",
                "A\tB\norder note next",
            ),
            (
                r"{\rtf1 a{\shp{\*\shpinst{\shptxt box}}{\shprslt box}}{\*\annotation why}}",
                "a box  why ",
            ),
            // Other forms of what is shown elsewhere hold nothing more.
            (
                r"{\rtf1 a{\shprslt{\*\do{\dptxbxtext no}}{\object{\result no}}}b}",
                "ab",
            ),
            (r"{\rtf1 a{\*\do\dptxbx{\dptxbxtext box}}}", "a box "),
            (r"{\rtf1\ansi\ansicpg0 caf\'e9}", "café"),
            (r"{\rtf1\ansi\ansicpg850 caf\'82}", "café"),
            (
                r"{\rtf1\ansicpg1251{\fonttbl{\f0\fcharset0 A;}{\f1\cpg0 B;}}\f0 \'e9\f1 \'e9}",
                "éй",
            ),
            // Letters that are also the bytes of a byte-order mark.
            (r"{\rtf1\ansicpg1251 \'e8{\b \'ff\'fe\'f2 ok}}", "ияют ok"),
            (r"{\rtf1{\fonttbl{\f1\cpg1251\fcharset0 A;}}\f1 \'c4}", "Д"),
            (r"{\rtf1 {\info{\title \u-10179?}}a\u8364?}", "a€"),
        ];
        for (rtf, expected) in cases {
            assert_eq!(text(rtf), expected, "{rtf}");
        }
    }

    #[test]
    fn a_link_s_target_is_kept_apart_from_its_text() {
        let rtf = r#"{\rtf1 See {\field{\*\fldinst{Hyperlink }{"https://contoso.example/a%20b" \\o "tip"}}{\fldrslt{the plan}}}.}"#;
        let expected = Rtf::Text {
            text: "See the plan.".into(),
            links: vec![r#""https://contoso.example/a b"  "tip""#.into()],
        };
        assert_eq!(read(&stored(rtf)), Some(expected));
    }

    #[test]
    fn html_is_given_back_as_it_was() {
        let rtf = r#"{\rtf1\ansi\ansicpg1251\fromhtml1 {\*\htmltag64 <p class="a">}\htmlrtf {\htmlrtf0 \'c4\'e0 {\*\htmltag84 &amp;}\htmlrtf &\htmlrtf0  \u8364?{\*\mhtmltag84 no}{\*\htmltag72 </p>}\htmlrtf\par}\htmlrtf0 }"#;
        assert_eq!(html(rtf), "<p class=\"a\">Да &amp; €</p>");
        let left_out = r"{\rtf1\fromhtml1 A{\htmlrtf {\*\htmltag64 <b>}}B}";
        assert_eq!(html(left_out), "AB");
    }

    #[test]
    fn hostile_rtf_ends() {
        assert_eq!(
            read(&stored(&format!("{{\\rtf1 {}", "{".repeat(5000)))),
            None
        );
        assert_eq!(read(&stored("plain")), None);
        for end in [
            r"\",
            r"\'",
            r"\'f",
            r"\bin-5",
            r"\u99999999999",
            r"\uc-1\u5",
            r"\f-",
            r"\*",
        ] {
            text(&format!("{{\\rtf1 a{end}"));
        }
        // What the RTF declares and does not hold.
        assert_eq!(read(&stored(r"{\rtf1 a\bin9 b}")), None);
        let mut short = stored(r"{\rtf1 AB}");
        short[4] -= 2;
        assert_eq!(read(&short), None);
    }
}
