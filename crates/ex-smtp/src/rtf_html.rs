//! Rich Text (RTF) to HTML and to plain text, for messages whose only body is PidTagRtfCompressed.
//!
//! The HTML is
//! written as the lab writes it (tests/live/rich_text_probe.py, analysis/live/rich-text.txt): one `<div>` per paragraph
//! with the differences from the document's usual font, lists, tables with their columns, links. A picture in the RTF
//! itself becomes `rtfimage://` and an attachment's place `objattph://`, which the caller links to the attachment.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

/// Formatting runs and paragraphs kept; what comes after goes on without new formatting (the input is the client's).
const MAX_PIECES: usize = 200_000;
/// Deepest table in a table.
const MAX_TABLES: usize = 8;
/// What stands in the text for an attachment, a picture (its size follows in `Run::size_px`) and a line break.
const ATTACHMENT: char = '\u{FFFC}';
const PICTURE: char = '\u{FFF9}';
const BREAK: char = '\n';

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dest {
    Text,
    Skip,
    Fonts,
    Colors,
    Field,
    Marker,
    Lists,
    Overrides,
    Picture,
}

type Rgb = (u8, u8, u8);
const BLACK: Rgb = (0, 0, 0);
const WHITE: Rgb = (255, 255, 255);

#[derive(Clone, PartialEq, Debug)]
struct Look {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    caps: bool,
    small_caps: bool,
    hidden: bool,
    /// 1 superscript, -1 subscript.
    script: i8,
    font: i32,
    /// Half points.
    size: i32,
    color: Rgb,
    /// A highlight; white is none.
    back: Rgb,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// `levelnfc` of the list a paragraph is in (23 = bullet).
type Numbering = i32;

#[derive(Clone, PartialEq, Debug, Default)]
struct Shape {
    align: Align,
    left: i32,
    right: i32,
    first: i32,
    before: i32,
    after: i32,
    list: Option<Numbering>,
    table: usize,
}

#[derive(Clone)]
struct State {
    dest: Dest,
    skip: usize,
    look: Look,
    link: Option<Rc<str>>,
    /// In `\nesttableprops`: the row definition is that of a table in a cell.
    nested: bool,
}

#[derive(Debug)]
struct Run {
    text: String,
    look: Look,
    link: Option<Rc<str>>,
    size_px: Option<(i32, i32)>,
}

#[derive(Debug, Default)]
struct Para {
    shape: Shape,
    runs: Vec<Run>,
    marker: String,
}

#[derive(Debug)]
enum Block {
    Para(Para),
    Table(Table),
}

#[derive(Clone, Copy, Default, Debug)]
struct Cell {
    right: i32,
    back: Option<Rgb>,
    across: bool,
    down: bool,
}

#[derive(Clone, Default, Debug)]
struct RowShape {
    left: Option<i32>,
    cells: Vec<Cell>,
    next: Cell,
}

#[derive(Debug, Default)]
struct Row {
    shape: RowShape,
    cells: Vec<Vec<Block>>,
}

#[derive(Debug, Default)]
struct Table {
    rows: Vec<Row>,
}

#[derive(Default)]
struct Level {
    table: Table,
    cells: Vec<Vec<Block>>,
    blocks: Vec<Block>,
}

struct Reader<'a> {
    rtf: &'a [u8],
    at: usize,
    st: State,
    stack: Vec<State>,
    shape: Shape,
    starred: bool,
    uc_left: usize,
    high: Option<u16>,
    /// Bytes not decoded yet (a double-byte character may come in two pieces).
    bytes: Vec<u8>,
    fonts: HashMap<i32, (String, &'static str)>,
    font_now: i32,
    charset: &'static str,
    default_font: i32,
    colors: Vec<Rgb>,
    color: Rgb,
    inst: String,
    lists: HashMap<i32, Vec<Numbering>>,
    list_levels: Vec<Numbering>,
    list_of: HashMap<i32, i32>,
    list_id: i32,
    ls: i32,
    ilvl: i32,
    pn: Option<Numbering>,
    marker: String,
    picture: (i32, i32),
    runs: Vec<Run>,
    levels: Vec<Level>,
    /// The row definition of a table and of one in a cell.
    rows: [RowShape; 2],
    pieces: usize,
}

fn charset_of(fcharset: i32, ansi: &'static str) -> &'static str {
    match fcharset {
        77 => "macintosh",
        128 => "shift_jis",
        129 => "euc-kr",
        134 => "gb18030",
        136 => "big5",
        161 => "windows-1253",
        162 => "windows-1254",
        163 => "windows-1258",
        177 => "windows-1255",
        178 => "windows-1256",
        186 => "windows-1257",
        204 => "windows-1251",
        222 => "windows-874",
        238 => "windows-1250",
        2 => "windows-1252",
        _ => ansi,
    }
}

fn charset_of_code_page(cp: i32) -> &'static str {
    match cp {
        874 => "windows-874",
        932 => "shift_jis",
        936 => "gb18030",
        949 => "euc-kr",
        950 => "big5",
        1250 => "windows-1250",
        1251 => "windows-1251",
        1253 => "windows-1253",
        1254 => "windows-1254",
        1255 => "windows-1255",
        1256 => "windows-1256",
        1257 => "windows-1257",
        1258 => "windows-1258",
        10000 => "macintosh",
        65001 => "utf-8",
        _ => "windows-1252",
    }
}

fn decode(bytes: &[u8], charset: &str) -> String {
    if charset == "windows-1252" || bytes.is_ascii() {
        return bytes.iter().map(|b| crate::template_body::cp1252(*b)).collect();
    }
    match mail_parser::decoders::charsets::charset_decoder(charset.as_bytes()) {
        Some(d) => d(bytes),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

impl<'a> Reader<'a> {
    fn new(rtf: &'a [u8]) -> Self {
        let look = Look { bold: false, italic: false, underline: false, strike: false, caps: false, small_caps: false, hidden: false, script: 0, font: 0, size: 24, color: BLACK, back: WHITE };
        Reader {
            rtf,
            at: 0,
            st: State { dest: Dest::Text, skip: 1, look, link: None, nested: false },
            stack: Vec::new(),
            shape: Shape::default(),
            starred: false,
            uc_left: 0,
            high: None,
            bytes: Vec::new(),
            fonts: HashMap::new(),
            font_now: 0,
            charset: "windows-1252",
            default_font: 0,
            colors: Vec::new(),
            color: BLACK,
            inst: String::new(),
            lists: HashMap::new(),
            list_levels: Vec::new(),
            list_of: HashMap::new(),
            list_id: 0,
            ls: 0,
            ilvl: 0,
            pn: None,
            marker: String::new(),
            picture: (0, 0),
            runs: Vec::new(),
            levels: vec![Level::default()],
            rows: Default::default(),
            pieces: 0,
        }
    }

    fn flush(&mut self) {
        if self.bytes.is_empty() {
            return;
        }
        let font = if self.st.dest == Dest::Fonts { self.font_now } else { self.st.look.font };
        let charset = self.fonts.get(&font).map_or(self.charset, |f| f.1);
        let bytes = std::mem::take(&mut self.bytes);
        let text = decode(&bytes, charset);
        self.put(&text, None);
    }

    fn byte(&mut self, b: u8) {
        if self.uc_left > 0 {
            self.uc_left -= 1;
        } else if matches!(self.st.dest, Dest::Text | Dest::Fonts | Dest::Colors | Dest::Field | Dest::Marker) {
            self.bytes.push(b);
        }
    }

    fn ch(&mut self, c: char) {
        if self.uc_left > 0 {
            self.uc_left -= 1;
            return;
        }
        self.flush();
        self.put(c.encode_utf8(&mut [0; 4]), None);
    }

    fn put(&mut self, text: &str, size_px: Option<(i32, i32)>) {
        match self.st.dest {
            Dest::Skip | Dest::Lists | Dest::Overrides | Dest::Picture => {}
            Dest::Fonts => {
                if let Some(f) = self.fonts.get_mut(&self.font_now)
                    && f.0.len() < 200
                {
                    f.0.push_str(text);
                }
            }
            Dest::Colors => {
                for _ in text.matches(';') {
                    // An entry without a color (the automatic one) is black.
                    let color = std::mem::take(&mut self.color);
                    if self.colors.len() < 10_000 {
                        self.colors.push(color);
                    }
                }
            }
            Dest::Field => {
                if self.inst.len() < 8192 {
                    self.inst.push_str(text);
                }
            }
            Dest::Marker => {
                if self.marker.len() < 64 {
                    self.marker.push_str(text);
                }
            }
            Dest::Text => {
                if self.st.look.hidden {
                    return;
                }
                // The text of a document is free of the characters that stand for objects.
                let own = text.chars().next().filter(|c| text.len() == c.len_utf8() && matches!(*c, ATTACHMENT | PICTURE | BREAK));
                let clean: String = match own {
                    Some(c) => c.to_string(),
                    None => text.chars().filter(|c| *c == '\t' || !(c.is_control() || matches!(*c, ATTACHMENT | PICTURE))).collect(),
                };
                let full = self.pieces >= MAX_PIECES && !self.runs.is_empty();
                match self.runs.last_mut() {
                    Some(r) if size_px.is_none() && r.size_px.is_none() && (full || (r.look == self.st.look && r.link == self.st.link)) => r.text.push_str(&clean),
                    _ if full => {}
                    _ => {
                        self.pieces += 1;
                        self.runs.push(Run { text: clean, look: self.st.look.clone(), link: self.st.link.clone(), size_px });
                    }
                }
            }
        }
    }

    /// Ends the paragraph; a cell that ends without text after its last paragraph adds none.
    fn paragraph(&mut self, at_cell_end: bool) {
        self.flush();
        let mut shape = self.shape.clone();
        let levels = shape.table.min(MAX_TABLES);
        self.set_level(levels);
        let marker = std::mem::take(&mut self.marker);
        let by_table = (self.ls > 0).then(|| {
            let levels = self.list_of.get(&self.ls).and_then(|id| self.lists.get(id));
            levels.and_then(|l| l.get(self.ilvl.clamp(0, 8) as usize).copied()).unwrap_or(23)
        });
        shape.list = by_table.filter(|n| *n != 255).or_else(|| self.pn.filter(|_| !marker.is_empty()));
        if at_cell_end && self.runs.is_empty() {
            return;
        }
        if self.pieces >= MAX_PIECES && !at_cell_end {
            if let Some(r) = self.runs.last_mut() {
                r.text.push(BREAK);
            }
            return;
        }
        self.pieces += 1;
        let runs = std::mem::take(&mut self.runs);
        if let Some(l) = self.levels.last_mut() {
            l.blocks.push(Block::Para(Para { shape, runs, marker }));
        }
    }

    /// Opens tables or ends them until `depth` tables are open.
    fn set_level(&mut self, depth: usize) {
        while self.levels.len() > depth + 1 {
            let Some(mut l) = self.levels.pop() else { return };
            if !l.blocks.is_empty() || !l.cells.is_empty() {
                // A row that never ended.
                if !l.blocks.is_empty() {
                    l.cells.push(std::mem::take(&mut l.blocks));
                }
                let cells = std::mem::take(&mut l.cells);
                let shape = self.rows[usize::from(self.levels.len() > 1)].clone();
                l.table.rows.push(Row { shape, cells });
            }
            if let Some(p) = self.levels.last_mut()
                && !l.table.rows.is_empty()
            {
                p.blocks.push(Block::Table(l.table));
            }
        }
        while self.levels.len() < depth + 1 {
            self.levels.push(Level::default());
        }
    }

    fn cell(&mut self, depth: usize) {
        self.shape.table = depth;
        self.paragraph(true);
        if self.pieces >= MAX_PIECES {
            return;
        }
        self.pieces += 1;
        if let Some(l) = self.levels.last_mut() {
            let blocks = std::mem::take(&mut l.blocks);
            l.cells.push(blocks);
        }
    }

    fn end_row(&mut self, depth: usize) {
        self.flush();
        self.set_level(depth);
        if let Some(l) = self.levels.last_mut()
            && !l.cells.is_empty()
        {
            let cells = std::mem::take(&mut l.cells);
            l.table.rows.push(Row { shape: self.rows[usize::from(depth > 1)].clone(), cells });
        }
    }

    fn pop(&mut self) {
        self.flush();
        let was = self.st.dest;
        let Some(s) = self.stack.pop() else { return };
        self.st = s;
        if was == self.st.dest {
            return;
        }
        match was {
            Dest::Field => {
                let inst = std::mem::take(&mut self.inst);
                self.st.link = link_of(&inst).map(Rc::from);
            }
            Dest::Picture => {
                let (w, h) = std::mem::take(&mut self.picture);
                // The goal size in twips, written in pixels of 1/120 inch.
                self.put(PICTURE.encode_utf8(&mut [0; 4]), Some((w / 12, h / 12)));
            }
            _ => {}
        }
    }

    fn run(&mut self) {
        while let Some(&c) = self.rtf.get(self.at) {
            self.at += 1;
            match c {
                b'{' => {
                    self.flush();
                    self.uc_left = 0;
                    self.stack.push(self.st.clone());
                    self.starred = false;
                }
                b'}' => {
                    self.uc_left = 0;
                    self.pop();
                }
                b'\r' | b'\n' => {}
                b'\\' => self.control(),
                _ => self.byte(c),
            }
        }
        self.flush();
        if !self.runs.is_empty() {
            self.paragraph(false);
        }
        self.set_level(0);
    }

    fn control(&mut self) {
        let Some(&n) = self.rtf.get(self.at) else { return };
        if !n.is_ascii_alphabetic() {
            self.at += 1;
            match n {
                b'\\' | b'{' | b'}' => self.byte(n),
                b'~' => self.ch('\u{a0}'),
                b'_' => self.ch('-'),
                b'*' => self.starred = true,
                b'\r' | b'\n' => self.paragraph(false),
                b'\'' => {
                    let hex = self.rtf.get(self.at..self.at + 2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                    if let Some(b) = hex {
                        self.at += 2;
                        self.byte(b);
                    }
                }
                _ => {}
            }
            return;
        }
        let start = self.at;
        while self.rtf.get(self.at).is_some_and(u8::is_ascii_alphabetic) {
            self.at += 1;
        }
        let word = std::str::from_utf8(&self.rtf[start..self.at]).unwrap_or_default();
        let digits = self.at + usize::from(self.rtf.get(self.at) == Some(&b'-'));
        let mut end = digits;
        while end - digits < 10 && self.rtf.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        let param = if end > digits { std::str::from_utf8(&self.rtf[self.at..end]).ok().and_then(|d| d.parse::<i64>().ok()).map(|v| v.clamp(-1_000_000, 1_000_000) as i32) } else { None };
        // `\bin` counts the bytes that follow; a length is not cut to size like the others.
        let length = if word == "bin" { std::str::from_utf8(&self.rtf[digits..end]).ok().and_then(|d| d.parse::<usize>().ok()).unwrap_or(0) } else { 0 };
        if end > digits {
            self.at = end;
        }
        if self.rtf.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        self.at = self.at.saturating_add(length).min(self.rtf.len());
        let starred = std::mem::take(&mut self.starred);
        self.word(word, param, starred);
    }

    fn word(&mut self, word: &str, param: Option<i32>, starred: bool) {
        let on = param != Some(0);
        let n = param.unwrap_or(0);
        if word == "u" {
            let Some(v) = param else { return };
            self.flush();
            let unit = (v & 0xFFFF) as u16;
            let units = match (self.high.take(), unit) {
                (Some(h), 0xDC00..=0xDFFF) => vec![h, unit],
                (_, 0xD800..=0xDBFF) => {
                    self.high = Some(unit);
                    Vec::new()
                }
                _ => vec![unit],
            };
            if !units.is_empty() {
                let text = String::from_utf16_lossy(&units);
                self.put(&text, None);
            }
            self.uc_left = self.st.skip;
            return;
        }
        if self.uc_left > 0 && !matches!(word, "uc") {
            self.uc_left -= 1;
            return;
        }
        self.flush();
        // The groups that are not text.
        match word {
            "fonttbl" => self.st.dest = Dest::Fonts,
            "colortbl" => self.st.dest = Dest::Colors,
            "fldinst" => {
                self.inst.clear();
                self.st.dest = Dest::Field;
            }
            "listtext" | "pntext" if self.st.dest == Dest::Text => {
                self.marker.clear();
                self.st.dest = Dest::Marker;
            }
            "listtable" => self.st.dest = Dest::Lists,
            "listoverridetable" => self.st.dest = Dest::Overrides,
            "pict" if self.st.dest == Dest::Text => {
                self.picture = (0, 0);
                self.st.dest = Dest::Picture;
            }
            "stylesheet" | "info" | "header" | "footer" | "headerl" | "headerr" | "headerf" | "footerl" | "footerr" | "footerf" | "generator" | "rsidtbl" | "themedata"
            | "colorschememapping" | "datastore" | "latentstyles" | "filetbl" | "xmlnstbl" | "mhtmltag" | "nonesttables" | "pntxta" | "pntxtb" | "objdata" | "objclass" | "objname" | "bkmkstart"
            | "bkmkend" | "revtbl" | "leveltext" | "levelnumbers" | "panose" | "falt" => self.st.dest = Dest::Skip,
            "pn" => {}
            "nesttableprops" => self.st.nested = true,
            "ansicpg" => self.charset = charset_of_code_page(n),
            "mac" => self.charset = "macintosh",
            "deff" => {
                self.default_font = n;
                self.st.look.font = n;
            }
            "uc" => self.st.skip = param.unwrap_or(1).clamp(0, 8) as usize,
            _ if starred => self.st.dest = Dest::Skip,
            _ => {}
        }
        match self.st.dest {
            Dest::Fonts => match word {
                "f" => {
                    self.font_now = n;
                    if self.fonts.len() < 10_000 {
                        self.fonts.insert(n, (String::new(), self.charset));
                    }
                }
                "fcharset" => {
                    let cs = charset_of(n, self.charset);
                    if let Some(f) = self.fonts.get_mut(&self.font_now) {
                        f.1 = cs;
                    }
                }
                _ => {}
            },
            Dest::Colors => match word {
                "red" => self.color.0 = n.clamp(0, 255) as u8,
                "green" => self.color.1 = n.clamp(0, 255) as u8,
                "blue" => self.color.2 = n.clamp(0, 255) as u8,
                _ => {}
            },
            Dest::Lists => match word {
                "levelnfc" => {
                    if self.list_levels.len() < 9 {
                        self.list_levels.push(n);
                    }
                }
                "listid" => {
                    let levels = std::mem::take(&mut self.list_levels);
                    if self.lists.len() < 10_000 {
                        self.lists.insert(n, levels);
                    }
                }
                _ => {}
            },
            Dest::Overrides => match word {
                "listid" => self.list_id = n,
                "ls" if self.list_of.len() < 10_000 => {
                    self.list_of.insert(n, self.list_id);
                }
                _ => {}
            },
            Dest::Picture => match word {
                "picwgoal" => self.picture.0 = n.max(0),
                "pichgoal" => self.picture.1 = n.max(0),
                _ => {}
            },
            Dest::Text => self.text_word(word, param, n, on),
            Dest::Skip | Dest::Field | Dest::Marker => {}
        }
    }

    fn text_word(&mut self, word: &str, param: Option<i32>, n: i32, on: bool) {
        let color = usize::try_from(n).ok().and_then(|n| self.colors.get(n)).copied();
        let row = &mut self.rows[usize::from(self.st.nested)];
        let look = &mut self.st.look;
        match word {
            "b" => look.bold = on,
            "i" => look.italic = on,
            "ul" | "uld" | "uldb" | "ulw" | "ulwave" | "uldash" | "ulth" => look.underline = on,
            "ulnone" => look.underline = false,
            "strike" | "striked" => look.strike = on,
            "caps" => look.caps = on,
            "scaps" => look.small_caps = on,
            "v" => look.hidden = on,
            "super" => look.script = i8::from(on),
            "sub" => look.script = -i8::from(on),
            "nosupersub" => look.script = 0,
            "f" => look.font = n,
            "fs" => look.size = param.unwrap_or(24).clamp(2, 3276),
            // Text starts out black, white text is made gray.
            "cf" => {
                if let Some(c) = color {
                    look.color = if c == WHITE { (0xCF, 0xCF, 0xCF) } else { c };
                }
            }
            "highlight" | "cb" | "chcbpat" => look.back = if n == 0 { WHITE } else { color.unwrap_or(look.back) },
            "plain" => *look = Look { bold: false, italic: false, underline: false, strike: false, caps: false, small_caps: false, hidden: false, script: 0, font: self.default_font, size: 24, color: BLACK, back: WHITE },
            "pard" => {
                self.shape = Shape::default();
                (self.ls, self.ilvl, self.pn) = (0, 0, None);
            }
            "ql" => self.shape.align = Align::Left,
            "qc" => self.shape.align = Align::Center,
            "qr" => self.shape.align = Align::Right,
            "qj" => self.shape.align = Align::Justify,
            "li" | "lin" => self.shape.left = n.clamp(-31680, 31680),
            "ri" | "rin" => self.shape.right = n.clamp(-31680, 31680),
            "fi" => self.shape.first = n.clamp(-31680, 31680),
            "sb" => self.shape.before = n.clamp(0, 31680),
            "sa" => self.shape.after = n.clamp(0, 31680),
            "ls" => self.ls = n,
            "ilvl" => self.ilvl = n,
            "pnlvlblt" => self.pn = Some(23),
            "pnlvlbody" | "pnlvl" | "pndec" => self.pn = Some(0),
            "pnucrm" => self.pn = Some(1),
            "pnlcrm" => self.pn = Some(2),
            "pnucltr" => self.pn = Some(3),
            "pnlcltr" => self.pn = Some(4),
            "intbl" => self.shape.table = self.shape.table.max(1),
            "itap" => self.shape.table = n.clamp(0, MAX_TABLES as i32) as usize,
            "par" | "sect" | "page" => {
                // A page break at the start of a paragraph is none in HTML.
                if word == "par" || !self.runs.is_empty() {
                    self.paragraph(false);
                }
            }
            "line" => self.put("\n", None),
            "tab" => self.put("\t", None),
            "emdash" => self.put("\u{2014}", None),
            "endash" => self.put("\u{2013}", None),
            "emspace" => self.put("\u{2003}", None),
            "enspace" => self.put("\u{2002}", None),
            "bullet" => self.put("\u{2022}", None),
            "lquote" => self.put("\u{2018}", None),
            "rquote" => self.put("\u{2019}", None),
            "ldblquote" => self.put("\u{201C}", None),
            "rdblquote" => self.put("\u{201D}", None),
            "objattph" => self.put(ATTACHMENT.encode_utf8(&mut [0; 4]), None),
            "trowd" => *row = RowShape::default(),
            "trleft" => row.left = Some(n.clamp(-31680, 31680)),
            "clcbpat" => row.next.back = if n == 0 { None } else { color.filter(|c| *c != WHITE).or(row.next.back) },
            "clmrg" => row.next.across = true,
            "clvmrg" => row.next.down = true,
            "cellx" => {
                let mut c = std::mem::take(&mut row.next);
                c.right = n.clamp(-31680, 317_440);
                if row.cells.len() < 200 {
                    row.cells.push(c);
                }
            }
            "cell" => self.cell(1),
            "nestcell" => {
                let depth = self.shape.table.max(2);
                self.cell(depth);
            }
            "row" => self.end_row(1),
            "nestrow" => {
                let depth = self.levels.len().saturating_sub(1).max(2);
                self.end_row(depth);
            }
            _ => {}
        }
    }
}

/// The address of a `HYPERLINK` field.
fn link_of(inst: &str) -> Option<String> {
    let rest = inst.trim_start();
    if !rest.get(..9)?.eq_ignore_ascii_case("HYPERLINK") {
        return None;
    }
    let mut rest = rest[9..].trim_start();
    let mut anchor = false;
    if let Some(r) = rest.strip_prefix("\\l") {
        anchor = true;
        rest = r.trim_start();
    }
    let target = match rest.strip_prefix('"') {
        Some(r) => r.split('"').next().unwrap_or_default(),
        None => rest.split_whitespace().next().unwrap_or_default(),
    }
    .trim();
    let scheme: String = target.split(':').next().unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    if target.is_empty() || matches!(scheme.as_str(), "javascript" | "vbscript" | "data") {
        return None;
    }
    Some(if anchor { format!("#{target}") } else { target.to_owned() })
}

struct Writer<'a> {
    r: &'a Reader<'a>,
    font: i32,
    size: i32,
}

/// Twips in points, as Exchange writes them: one decimal, none when it is zero.
fn points(twips: i32) -> String {
    let tenths = twips / 2;
    let sign = if tenths < 0 { "-" } else { "" };
    let t = tenths.unsigned_abs();
    if t.is_multiple_of(10) { format!("{sign}{}pt", t / 10) } else { format!("{sign}{}.{}pt", t / 10, t % 10) }
}

/// The `size` of a `<font>` for a size in half points.
fn font_size(half: i32) -> u8 {
    match half {
        ..=16 => 1,
        17..=22 => 2,
        23..=26 => 3,
        27..=32 => 4,
        33..=42 => 5,
        43..=62 => 6,
        _ => 7,
    }
}

fn color_name((r, g, b): (u8, u8, u8)) -> String {
    let name = match (r, g, b) {
        (0, 0, 0) => "black",
        (0, 0, 128) => "navy",
        (0, 0, 255) => "blue",
        (0, 128, 0) => "green",
        (0, 128, 128) => "teal",
        (0, 255, 0) => "lime",
        (0, 255, 255) => "aqua",
        (128, 0, 0) => "maroon",
        (128, 0, 128) => "purple",
        (128, 128, 0) => "olive",
        (128, 128, 128) => "gray",
        (192, 192, 192) => "silver",
        (255, 0, 0) => "red",
        (255, 0, 255) => "fuchsia",
        (255, 255, 0) => "yellow",
        (255, 255, 255) => "white",
        _ => return format!("#{r:02X}{g:02X}{b:02X}"),
    };
    name.to_owned()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

impl Writer<'_> {
    fn face(&self, font: i32) -> String {
        self.r.fonts.get(&font).map(|f| f.0.trim().trim_end_matches(';').trim().to_owned()).unwrap_or_default()
    }

    fn blocks(&self, out: &mut String, blocks: &[Block]) {
        let mut i = 0;
        while i < blocks.len() {
            match &blocks[i] {
                Block::Table(t) => {
                    self.table(out, t);
                    i += 1;
                }
                Block::Para(p) => match p.shape.list {
                    Some(n) => {
                        let same = |b: &Block| matches!(b, Block::Para(q) if q.shape.list == Some(n) && q.shape.left == p.shape.left);
                        let end = i + blocks[i..].iter().take_while(|b| same(b)).count();
                        let bullet = n == 23;
                        let tag = if bullet { "ul" } else { "ol" };
                        let start = p.marker.chars().filter(char::is_ascii_digit).take(6).collect::<String>().parse::<u32>().ok().filter(|s| *s > 1 && n == 0);
                        let kind = match n {
                            1 => " type=\"I\"",
                            2 => " type=\"i\"",
                            3 => " type=\"A\"",
                            4 => " type=\"a\"",
                            _ => "",
                        };
                        let _ = write!(out, "<{tag}{kind}");
                        if let Some(s) = start {
                            let _ = write!(out, " start=\"{s}\"");
                        }
                        let _ = writeln!(out, " style=\"margin:0;padding-left:{};\">", points(p.shape.left));
                        for b in &blocks[i..end] {
                            if let Block::Para(q) = b {
                                out.push_str("<li>");
                                self.runs(out, q);
                                out.push_str("</li>");
                            }
                        }
                        let _ = writeln!(out, "</{tag}>");
                        i = end;
                    }
                    None => {
                        let (attr, style) = self.shape(&p.shape);
                        let _ = write!(out, "<div{attr}");
                        if !style.is_empty() {
                            let _ = write!(out, " style=\"{style}\"");
                        }
                        out.push('>');
                        self.runs(out, p);
                        out.push_str("</div>\n");
                        i += 1;
                    }
                },
            }
        }
    }

    fn shape(&self, s: &Shape) -> (&'static str, String) {
        let (attr, align) = match s.align {
            Align::Left => ("", ""),
            Align::Center => (" align=\"center\"", "text-align:center;"),
            Align::Right => ("", "text-align:right;"),
            Align::Justify => (" align=\"left\"", "text-align:justify;"),
        };
        let mut style = align.to_owned();
        for (name, v) in [("text-indent", s.first), ("margin-top", s.before), ("margin-bottom", s.after), ("padding-right", s.right), ("padding-left", s.left)] {
            if v != 0 {
                let _ = write!(style, "{name}:{};", points(v));
            }
        }
        (attr, style)
    }

    fn table(&self, out: &mut String, t: &Table) {
        // The columns are the cell edges of all rows.
        let left = t.rows.iter().map(|r| r.shape.left.unwrap_or(-108)).min().unwrap_or(-108);
        let mut edges: Vec<i32> = t.rows.iter().flat_map(|r| r.shape.cells.iter().map(|c| c.right)).filter(|e| *e > left).collect();
        edges.sort_unstable();
        edges.dedup();
        edges.truncate(400);
        // Exchange writes the width attribute in pixels of 1/120 inch.
        let width = |twips: i32| format!(" width=\"{}\" style=\"width:{};\"", twips / 12, points(twips));
        match edges.last() {
            Some(e) => {
                let _ = writeln!(out, "<table{}>", width(e - left));
                let mut from = left;
                for e in &edges {
                    let _ = writeln!(out, "<col{}>", width(e - from));
                    from = *e;
                }
            }
            None => out.push_str("<table>\n"),
        }
        let column = |x: i32| edges.partition_point(|e| *e < x);
        // Cells that a cell above covers: (row, right edge).
        let covered: HashSet<(usize, i32)> =
            t.rows.iter().enumerate().skip(1).flat_map(|(i, r)| r.shape.cells.iter().filter(|c| c.down).map(move |c| (i, c.right))).filter(|(i, e)| t.rows[i - 1].shape.cells.iter().any(|c| c.right == *e)).collect();
        for (i, row) in t.rows.iter().enumerate() {
            out.push_str("<tr>\n");
            let mut from = left;
            let mut at = 0;
            while at < row.cells.len() {
                let def = row.shape.cells.get(at).copied();
                let mut end = at + 1;
                while row.shape.cells.get(end).is_some_and(|c| c.across) && end < row.cells.len() {
                    end += 1;
                }
                let right = row.shape.cells.get(end - 1).map(|c| c.right);
                if def.is_some() && right.is_some_and(|e| covered.contains(&(i, e))) {
                    from = right.unwrap_or(from);
                    at = end;
                    continue;
                }
                out.push_str("<td");
                if let Some(e) = right {
                    let span = (column(e) + 1).saturating_sub(if from <= left { 0 } else { column(from) + 1 });
                    if span > 1 {
                        let _ = write!(out, " colspan=\"{span}\"");
                    }
                    let down = (i + 1..t.rows.len()).take_while(|j| covered.contains(&(*j, e))).count();
                    if down > 0 {
                        let _ = write!(out, " rowspan=\"{}\"", down + 1);
                    }
                    from = e;
                }
                let blocks = &row.cells[at];
                // The first paragraph stands in the cell itself, its alignment is the cell's.
                let first = match blocks.first() {
                    Some(Block::Para(p)) if p.shape.list.is_none() => Some(p),
                    _ => None,
                };
                let (attr, mut style) = first.map(|p| self.shape(&p.shape)).unwrap_or_default();
                out.push_str(attr);
                if let Some(c) = def.and_then(|d| d.back).map(color_name) {
                    let _ = write!(style, "background-color:{c};");
                }
                if !style.is_empty() {
                    let _ = write!(out, " style=\"{style}\"");
                }
                out.push('>');
                let rest = match first {
                    Some(p) => {
                        self.runs(out, p);
                        &blocks[1..]
                    }
                    None => {
                        if blocks.is_empty() {
                            out.push_str("&nbsp;");
                        }
                        &blocks[..]
                    }
                };
                if !rest.is_empty() {
                    out.push('\n');
                    self.blocks(out, rest);
                }
                out.push_str("</td>\n");
                at = end;
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</table>\n");
    }

    fn runs(&self, out: &mut String, p: &Para) {
        if p.runs.iter().all(|r| r.text.is_empty()) {
            out.push_str("&nbsp;");
            return;
        }
        let mut column = 0;
        let mut link: Option<&Rc<str>> = None;
        for (i, r) in p.runs.iter().enumerate() {
            if r.text.is_empty() {
                continue;
            }
            if link != r.link.as_ref() {
                if link.is_some() {
                    out.push_str("</a>");
                }
                link = r.link.as_ref();
                if let Some(l) = link {
                    let _ = write!(out, "<a href=\"{}\">", escape(l));
                }
            }
            let next = p.runs[i + 1..].iter().find_map(|r| r.text.chars().next());
            let mut close: Vec<&str> = Vec::new();
            let look = &r.look;
            let (mut font, mut style) = (String::new(), String::new());
            let face = self.face(look.font);
            if !face.is_empty() && look.font != self.font {
                let _ = write!(font, " face=\"{}\"", escape(&face));
            }
            if look.script != 0 {
                // Superscript and subscript are written in two thirds of the size.
                let _ = write!(font, " size=\"{}\"", font_size(look.size * 2 / 3));
                let _ = write!(style, "font-size:{};", points(look.size * 10 * 2 / 3));
            } else if look.size != self.size {
                let _ = write!(font, " size=\"{}\"", font_size(look.size));
                let _ = write!(style, "font-size:{};", points(look.size * 10));
            }
            if look.color != BLACK {
                let c = color_name(look.color);
                let _ = write!(font, " color=\"{c}\"");
            }
            if look.back != WHITE {
                let c = color_name(look.back);
                let _ = write!(style, "background-color:{c};");
            }
            if look.caps {
                style.push_str("text-transform:uppercase;");
            }
            if look.small_caps {
                style.push_str("font-variant:small-caps;");
            }
            if !font.is_empty() {
                let _ = write!(out, "<font{font}>");
                close.push("</font>");
            }
            if !style.is_empty() {
                let _ = write!(out, "<span style=\"{style}\">");
                close.push("</span>");
            }
            for (on, open, end) in [
                (look.bold, "<b>", "</b>"),
                (look.italic, "<i>", "</i>"),
                (look.underline, "<u>", "</u>"),
                (look.strike, "<strike>", "</strike>"),
                (look.script > 0, "<sup>", "</sup>"),
                (look.script < 0, "<sub>", "</sub>"),
            ] {
                if on {
                    out.push_str(open);
                    close.push(end);
                }
            }
            let mut chars = r.text.chars().peekable();
            while let Some(c) = chars.next() {
                let after = chars.peek().copied().or(next);
                match c {
                    ' ' => {
                        // Spaces HTML would drop are no-break spaces, the last of several is a space.
                        out.push_str(if after == Some(' ') || (column == 0 && after.is_some_and(|a| a != ' ') && !ends_with_space(out)) { "&nbsp;" } else { " " });
                        column += 1;
                    }
                    '\t' => {
                        let n = 8 - column % 8;
                        for _ in 1..n {
                            out.push_str("&nbsp;");
                        }
                        out.push(' ');
                        column += n;
                    }
                    BREAK => {
                        out.push_str("<br>\n");
                        column = 0;
                    }
                    ATTACHMENT => out.push_str("<img src=\"objattph://\">"),
                    PICTURE => {
                        out.push_str("<img");
                        if let Some((w, h)) = r.size_px.filter(|(w, h)| *w > 0 && *h > 0) {
                            let _ = write!(out, " width=\"{w}\" height=\"{h}\"");
                        }
                        out.push_str(" src=\"rtfimage://\">");
                    }
                    '\u{a0}' => {
                        out.push_str("&nbsp;");
                        column += 1;
                    }
                    '&' => {
                        out.push_str("&amp;");
                        column += 1;
                    }
                    '<' => {
                        out.push_str("&lt;");
                        column += 1;
                    }
                    '>' => {
                        out.push_str("&gt;");
                        column += 1;
                    }
                    _ => {
                        out.push(c);
                        column += 1;
                    }
                }
            }
            for c in close.iter().rev() {
                out.push_str(c);
            }
        }
        if link.is_some() {
            out.push_str("</a>");
        }
    }
}

fn ends_with_space(out: &str) -> bool {
    out.ends_with("&nbsp;")
}

fn read(rtf: &[u8]) -> (Reader<'_>, Vec<Block>) {
    let mut r = Reader::new(rtf);
    r.run();
    let blocks = r.levels.drain(..).flat_map(|l| l.blocks).collect();
    (r, blocks)
}

/// Every paragraph, in tables too.
fn each_para<'b>(blocks: &'b [Block], f: &mut impl FnMut(&'b Para)) {
    for b in blocks {
        match b {
            Block::Para(p) => f(p),
            Block::Table(t) => t.rows.iter().flat_map(|r| &r.cells).for_each(|c| each_para(c, f)),
        }
    }
}

/// The document as an HTML page.
pub fn to_html(rtf: &[u8]) -> String {
    let (r, blocks) = read(rtf);
    // The font and the size most of the text has stand around the body, the runs carry only their differences.
    let mut faces: HashMap<i32, usize> = HashMap::new();
    let mut sizes: HashMap<i32, usize> = HashMap::new();
    each_para(&blocks, &mut |p| {
        for run in &p.runs {
            *faces.entry(run.look.font).or_default() += run.text.len();
            *sizes.entry(run.look.size).or_default() += run.text.len();
        }
    });
    let most = |m: &HashMap<i32, usize>, default: i32| m.iter().max_by_key(|(k, n)| (**n, std::cmp::Reverse(**k))).map_or(default, |(k, _)| *k);
    let w = Writer { r: &r, font: most(&faces, r.default_font), size: most(&sizes, 24) };
    let mut out = String::from(
        "<html>\n<head>\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\n<meta name=\"Generator\" content=\"Microsoft Exchange Server\">\n<!-- converted from rtf -->\n\
         <style><!-- .EmailQuote { margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; } --></style>\n</head>\n<body>\n",
    );
    let face = w.face(w.font);
    let face = if face.is_empty() { String::new() } else { format!(" face=\"{}\"", escape(&face)) };
    let _ = writeln!(out, "<font{face} size=\"{}\"><span style=\"font-size:{};\">", font_size(w.size), points(w.size * 10));
    w.blocks(&mut out, &blocks);
    out.push_str("</span></font>\n</body>\n</html>\n");
    out
}

/// The document as plain text, lines ending in CRLF.
pub fn to_text(rtf: &[u8]) -> String {
    let (_, blocks) = read(rtf);
    let mut out = String::new();
    text_blocks(&mut out, &blocks, false);
    out
}

fn text_blocks(out: &mut String, blocks: &[Block], nested: bool) {
    for b in blocks {
        match b {
            Block::Para(p) => {
                text_para(out, p, 0);
                out.push_str("\r\n");
            }
            Block::Table(t) => {
                for row in &t.rows {
                    let mut column = 0;
                    for (i, cell) in row.cells.iter().enumerate() {
                        // Exchange sets apart the cells of the outer table only (lab: in1in2).
                        if i > 0 && !nested {
                            let n = 8 - column % 8;
                            out.extend(std::iter::repeat_n(' ', n));
                            column += n;
                        }
                        for (j, b) in cell.iter().enumerate() {
                            if j > 0 && !out.ends_with("\r\n") {
                                out.push_str("\r\n");
                                column = 0;
                            }
                            match b {
                                Block::Para(p) => column = text_para(out, p, column),
                                Block::Table(_) => {
                                    text_blocks(out, std::slice::from_ref(b), true);
                                    column = 0;
                                }
                            }
                        }
                    }
                    if !out.ends_with("\r\n") {
                        out.push_str("\r\n");
                    }
                }
            }
        }
    }
}

/// Writes a paragraph; answers the column it ends in.
fn text_para(out: &mut String, p: &Para, mut column: usize) -> usize {
    let push = |out: &mut String, c: char, column: &mut usize| match c {
        BREAK => {
            out.push_str("\r\n");
            *column = 0;
        }
        '\t' => {
            let n = 8 - *column % 8;
            out.extend(std::iter::repeat_n(' ', n));
            *column += n;
        }
        ATTACHMENT => {
            out.push(' ');
            *column += 1;
        }
        PICTURE => {
            out.push_str("[X]");
            *column += 3;
        }
        c => {
            out.push(if c == '\u{a0}' { ' ' } else { c });
            *column += 1;
        }
    };
    if let Some(n) = p.shape.list {
        let marker = if n == 23 { "\u{2022}".to_owned() } else { p.marker.trim().to_owned() };
        for c in marker.chars().chain(['\t']) {
            push(out, c, &mut column);
        }
    }
    let mut i = 0;
    while i < p.runs.len() {
        let link = &p.runs[i].link;
        let start = out.len();
        while i < p.runs.len() && p.runs[i].link == *link {
            for c in p.runs[i].text.chars() {
                push(out, c, &mut column);
            }
            i += 1;
        }
        if let Some(l) = link
            && out[start..].trim() != l.as_ref()
        {
            let _ = write!(out, "<{l}>");
            column += l.chars().count() + 2;
        }
    }
    column
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What stands in front of every case of tests/live/rich_text_probe.py.
    const TOP: &str = "{\\rtf1\\ansi\\ansicpg1252\\deff0{\\fonttbl{\\f0\\fswiss\\fcharset0 Calibri;}{\\f1\\froman\\fcharset0 Times New Roman;}{\\f2\\fnil\\fcharset2 Symbol;}\
                       {\\f3\\fswiss\\fcharset238 Arial CE;}}{\\colortbl ;\\red255\\green0\\blue0;\\red0\\green0\\blue255;\\red255\\green255\\blue0;}\r\n\\viewkind4\\uc1\\pard\\f0\\fs22 ";

    fn html(body: &str) -> String {
        let h = to_html(format!("{TOP}{body}}}").as_bytes());
        let inner = h.split("<span style=\"font-size:11pt;\">\n").nth(1).unwrap_or(&h);
        inner.split("</span></font>\n</body>").next().unwrap_or_default().to_owned()
    }

    fn text(body: &str) -> String {
        to_text(format!("{TOP}{body}}}").as_bytes())
    }

    #[test]
    fn paragraphs_and_spaces_are_written_as_the_lab_does() {
        assert_eq!(html(r"Hello world\par Second line\par\par After an empty one\par"), "<div>Hello world</div>\n<div>Second line</div>\n<div>&nbsp;</div>\n<div>After an empty one</div>\n");
        assert_eq!(
            html(&r"caf\'e9 @8364? @26085?@26412? {\f3 \'b3\'f3d\'9f} <b> & \lquote s\rquote  \endash  a\~b  two  spaces \emdash  \bullet\par".replace('@', "\\u")),
            "<div>café € 日本 <font face=\"Arial CE\">łódź</font> &lt;b&gt; &amp; ‘s’ – a&nbsp;b&nbsp; two&nbsp; spaces — •</div>\n"
        );
        assert_eq!(text(r"Hello world\par Second line\par\par After\par"), "Hello world\r\nSecond line\r\n\r\nAfter\r\n");
    }

    #[test]
    fn character_formatting_is_written_as_the_lab_does() {
        assert_eq!(
            html(r"Normal \b bold\b0  \i italic\i0  \ul under\ulnone  \strike gone\strike0  \cf1 red\cf0  \highlight3 marked\highlight0  \f1\fs36 big serif\f0\fs22  x\super 2\nosupersub  y\sub 3\nosupersub\par"),
            "<div>Normal <b>bold</b> <i>italic</i> <u>under</u> <strike>gone</strike> <font color=\"red\">red</font> <span style=\"background-color:yellow;\">marked</span> \
             <font face=\"Times New Roman\" size=\"5\"><span style=\"font-size:18pt;\">big serif</span></font> x<font size=\"1\"><span style=\"font-size:7.3pt;\"><sup>2</sup></span></font> \
             y<font size=\"1\"><span style=\"font-size:7.3pt;\"><sub>3</sub></span></font></div>\n"
        );
        assert_eq!(html(r"\caps caps\caps0  \v hidden\v0 shown {\b a}{\b b}\i c\par{\header head} z\par").lines().count(), 2);
        assert_eq!(html(r"\v hidden\v0 shown{\header head}\par"), "<div>shown</div>\n", "hidden text and page headers are left out");
    }

    #[test]
    fn paragraph_formatting_and_lists_are_written_as_the_lab_does() {
        assert_eq!(
            html(r"left\par\pard\qc centre\par\pard\qr right\par\pard\li720\fi-360\ri360 hanging\par\pard\sb240\sa120 spaced\par\pard\qj justified\line next line\tab tabbed\par"),
            "<div>left</div>\n<div align=\"center\" style=\"text-align:center;\">centre</div>\n<div style=\"text-align:right;\">right</div>\n\
             <div style=\"text-indent:-18pt;padding-right:18pt;padding-left:36pt;\">hanging</div>\n<div style=\"margin-top:12pt;margin-bottom:6pt;\">spaced</div>\n\
             <div align=\"left\" style=\"text-align:justify;\">justified<br>\nnext line&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; tabbed</div>\n"
        );
        let old = r"\pard{\pntext\f2\'B7\tab}{\*\pn\pnlvlblt\pnf2\pnindent0{\pntxtb\'B7}}\fi-360\li720 one\par{\pntext\f2\'B7\tab}two\par\pard after\par\pard{\pntext\f0 1.\tab}{\*\pn\pnlvlbody\pnf0\pnindent0\pnstart1\pndec{\pntxta.}}\fi-360\li720 first\par{\pntext\f0 2.\tab}second\par\pard end\par";
        assert_eq!(
            html(old),
            "<ul style=\"margin:0;padding-left:36pt;\">\n<li>one</li><li>two</li></ul>\n<div>after</div>\n<ol style=\"margin:0;padding-left:36pt;\">\n<li>first</li><li>second</li></ol>\n<div>end</div>\n"
        );
        assert_eq!(text(old), "•       one\r\n•       two\r\nafter\r\n1.      first\r\n2.      second\r\nend\r\n");
        let word = r"{\*\listtable{\list\listtemplateid1\listhybrid{\listlevel\levelnfc23{\leveltext\'01\'b7;}{\levelnumbers;}}{\listlevel\levelnfc0{\leveltext\'02\'01.;}{\levelnumbers\'01;}}\listid77}}{\*\listoverridetable{\listoverride\listid77\listoverridecount0\ls1}}\pard\plain\f0\fs22\ls1\ilvl0\fi-360\li720{\listtext\pard\plain\f2\'b7\tab}dot one\par{\listtext\pard\plain\f2\'b7\tab}dot two\par\pard\ls1\ilvl1\fi-360\li1440{\listtext 1.\tab}inner\par\pard after\par";
        assert_eq!(
            html(word),
            "<ul style=\"margin:0;padding-left:36pt;\">\n<li>dot one</li><li>dot two</li></ul>\n<ol style=\"margin:0;padding-left:72pt;\">\n<li>inner</li></ol>\n<div>after</div>\n"
        );
    }

    #[test]
    fn tables_are_written_as_the_lab_does() {
        assert_eq!(
            html(r"\trowd\clmgf\cellx2000\clmrg\cellx4000\clvmgf\cellx6000\pard\intbl wide\cell\cell tall\cell\row\trowd\cellx2000\cellx4000\clvmrg\cellx6000\pard\intbl\qc a\cell\pard\intbl b\cell\cell\row\pard after\par"),
            "<table width=\"509\" style=\"width:305.4pt;\">\n<col width=\"175\" style=\"width:105.4pt;\">\n<col width=\"166\" style=\"width:100pt;\">\n<col width=\"166\" style=\"width:100pt;\">\n\
             <tr>\n<td colspan=\"2\">wide</td>\n<td rowspan=\"2\">tall</td>\n</tr>\n<tr>\n<td align=\"center\" style=\"text-align:center;\">a</td>\n<td>b</td>\n</tr>\n</table>\n<div>after</div>\n"
        );
        let nested = r"\trowd\cellx3000\cellx6000\pard\intbl out\par\pard\intbl\itap2 in1\nestcell in2\nestcell{\*\nesttableprops\trowd\cellx1000\cellx2000\nestrow}{\nonesttables\par}\pard\intbl tail\cell right\cell\row\pard after\par";
        assert_eq!(
            html(nested),
            "<table width=\"509\" style=\"width:305.4pt;\">\n<col width=\"259\" style=\"width:155.4pt;\">\n<col width=\"250\" style=\"width:150pt;\">\n<tr>\n<td>out\n\
             <table width=\"175\" style=\"width:105.4pt;\">\n<col width=\"92\" style=\"width:55.4pt;\">\n<col width=\"83\" style=\"width:50pt;\">\n<tr>\n<td>in1</td>\n<td>in2</td>\n</tr>\n</table>\n\
             <div>tail</div>\n</td>\n<td>right</td>\n</tr>\n</table>\n<div>after</div>\n"
        );
        assert_eq!(text(r"\trowd\cellx2000\cellx5000\pard\intbl a1\cell b1\cell\row\pard after\par"), "a1      b1\r\nafter\r\n");
    }

    #[test]
    fn links_pictures_and_attachments_are_written_as_the_lab_does() {
        let link = r#"See {\field{\*\fldinst{HYPERLINK "https://example.test/a?b=1&c=2"}}{\fldrslt{\ul\cf2 the page}}} now\par"#;
        assert_eq!(html(link), "<div>See <a href=\"https://example.test/a?b=1&amp;c=2\"><font color=\"blue\"><u>the page</u></font></a> now</div>\n");
        assert_eq!(text(link), "See the page<https://example.test/a?b=1&c=2> now\r\n");
        assert!(!html(r#"{\field{\*\fldinst{HYPERLINK "java script:alert(1)"}}{\fldrslt x}}\par"#).contains("href"));
        assert_eq!(html(r"pic {\pict\pngblip\picwgoal750\pichgoal450 89504e47} end\par"), "<div>pic <img width=\"62\" height=\"37\" src=\"rtfimage://\"> end</div>\n");
        assert_eq!(html(r"above \objattph\'20 below\par"), "<div>above <img src=\"objattph://\">&nbsp; below</div>\n");
    }

    #[test]
    fn black_text_has_no_color_and_entry_zero_is_a_color_like_the_others() {
        let h = to_html(br"{\rtf1{\colortbl\red0\green128\blue0;\red0\green0\blue0;\red255\green255\blue255;}none \cf0 zero\cf1  one \cf9 far \cf2 pale \cf1\highlight1 on\highlight0  off\par}");
        assert!(
            h.contains("<div>none <font color=\"green\">zero</font> one far <font color=\"#CFCFCF\">pale </font><span style=\"background-color:black;\">on</span> off</div>"),
            "{h}"
        );
    }

    #[test]
    fn broken_documents_do_not_panic() {
        let whole = format!("{TOP}{}", r"\trowd\cellx-5\cellx9\intbl a\cell\row\itap9 x\nestcell\nestrow{\field{\*\fldinst HYPERLINK}}\u-10179?\u-8704?\'4\bin99999999999 x");
        for end in 0..whole.len() {
            let _ = (to_html(&whole.as_bytes()[..end]), to_text(&whole.as_bytes()[..end]));
        }
        for bad in ["}}}}", "{{{{", "\\", "\\'", "\\u", "{\\*", "\\cell\\row\\nestrow", "\\intbl\\itap3\\par\\row", "{\\rtf1\\u-10179?\\u-8704?}"] {
            let _ = (to_html(bad.as_bytes()), to_text(bad.as_bytes()));
        }
        assert!(to_text(b"{\\rtf1\\uc1 \\u-10179?\\u-8704?}").contains('\u{1F600}'));
        // Many formatting changes stay within bounds.
        let many = format!("{TOP}{}}}", "\\b a\\b0 b\\par".repeat(300_000));
        assert!(to_html(many.as_bytes()).len() < 64 << 20);
    }
}
