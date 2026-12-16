//! Read-only file sources. Stream each record and validate even non-selected cells.
use crate::Request;
use chrono::{Duration, NaiveDate};
use erp_flow_core::strict_csv::Checked;
use quick_xml::{
    Reader, XmlVersion,
    events::{BytesStart, Event},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
};
use tempfile::{SpooledTempFile, spooled_tempfile};
use zip::ZipArchive;

type Result<T> = std::result::Result<T, String>;
type Emit<'a> = dyn FnMut(Value) -> Result<()> + 'a;
const BAD_FILE: &str = "Cannot read source file";
const XML: &str = "Missing or malformed worksheet data";
const FORMULA: &str = "Replace formula or error cells with values";
const MISSING: &str = "Missing column names";
const LIMIT: &str = "Workbook exceeds the connector's size limits";
const META: u64 = 16 << 20;
const MAX_ROW: usize = 16 << 20;
const MAX_CELL: usize = 256 << 10;
const MAX_COLS: usize = 16384;

pub fn execute(req: &Request, emit: &mut Emit<'_>) -> Result<()> {
    if req.operation == "list_entities" && req.config.get("entities").is_none() {
        return emit(json!([]));
    }
    let entities = req.config["entities"]
        .as_object()
        .ok_or("Configure file entities")?;
    if req.operation == "list_entities" {
        let mut names: Vec<_> = entities.keys().collect();
        names.sort_unstable();
        return emit(json!(names));
    }
    if !matches!(req.operation.as_str(), "discover" | "rows") {
        return Err("Unsupported file operation".into());
    }
    let entry = entities
        .get(&req.entity)
        .ok_or("Configure a file for this entity")?;
    let path = req.base.join(
        entry["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or("Set a source file path")?,
    );
    // A Studio CSV node can name a tab-separated or extensionless input.
    let ext = match entry.get("format") {
        Some(kind) if kind == "csv" => "csv".to_owned(),
        Some(_) => return Err("Unsupported source file format".into()),
        None => path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase(),
    };
    if !matches!(ext.as_str(), "csv" | "xlsx") {
        return Err("Use CSV or XLSX".into());
    }
    let meta = path.symlink_metadata().map_err(|_| BAD_FILE)?;
    if !meta.is_file() {
        return Err(BAD_FILE.into());
    }
    let file = File::open(path).map_err(|_| BAD_FILE)?;
    let opened = file.metadata().map_err(|_| BAD_FILE)?;
    if !opened.is_file() || opened.len() != meta.len() {
        return Err(BAD_FILE.into());
    }
    if ext == "csv" {
        csv_rows(file, entry, req, emit)
    } else {
        xlsx_rows(file, entry, req, emit)
    }
}

// None means discovery emitted the schema. The data path retains only column indices.
fn project(
    req: &Request,
    headers: &[&str],
    kind: &str,
    emit: &mut Emit<'_>,
) -> Result<Option<Vec<usize>>> {
    if headers.is_empty() || headers.iter().any(|s| s.trim().is_empty()) {
        return Err(MISSING.into());
    }
    let positions: HashMap<_, _> = headers
        .iter()
        .copied()
        .enumerate()
        .map(|(i, s)| (s, i))
        .collect();
    if positions.len() != headers.len() {
        return Err("Duplicate column names".into());
    }
    if req.operation == "discover" {
        emit(Value::Object(
            headers
                .iter()
                .map(|s| (s.to_string(), json!({"type":kind,"label":s})))
                .collect(),
        ))?;
        Ok(None)
    } else {
        let mut positions = positions;
        let mut selected = Vec::with_capacity(req.fields.len());
        for field in &req.fields {
            selected.push(
                positions
                    .remove(field.as_str())
                    .ok_or("Missing columns in source or repeated selection")?,
            );
        }
        Ok(Some(selected))
    }
}

fn csv_rows(file: File, entry: &Value, req: &Request, emit: &mut Emit<'_>) -> Result<()> {
    let delim = entry
        .get("delimiter")
        .map_or(Some(","), Value::as_str)
        .filter(|d| d.len() == 1 && !d.contains(['"', '\r', '\n', '\0']))
        .ok_or("Unsupported CSV delimiter")?
        .as_bytes()[0];
    let label = entry
        .get("encoding")
        .map_or(Some("utf-8-sig"), Value::as_str)
        .ok_or("Invalid CSV encoding")?;
    let mut file = BufReader::new(file);
    let encoding = match label.to_ascii_lowercase().replace('_', "-").as_str() {
        "utf-8-sig" | "utf-8" | "utf8" | "ascii" | "us-ascii" => encoding_rs::UTF_8,
        "utf-16" | "utf16" => match file.fill_buf().map_err(|_| BAD_FILE)? {
            [0xff, 0xfe, ..] => encoding_rs::UTF_16LE,
            [0xfe, 0xff, ..] => encoding_rs::UTF_16BE,
            _ => return Err("UTF-16 CSV requires a byte order mark".into()),
        },
        "utf-16-le" => encoding_rs::UTF_16LE,
        "utf-16-be" => encoding_rs::UTF_16BE,
        other => {
            encoding_rs::Encoding::for_label(other.as_bytes()).ok_or("Unsupported CSV encoding")?
        }
    };
    // Raw UTF-8 reaches csv's strict validator without replacement decoding.
    let decode = encoding != encoding_rs::UTF_8;
    let reader: Box<dyn Read> = if decode {
        Box::new(
            encoding_rs_io::DecodeReaderBytesBuilder::new()
                .encoding(Some(encoding))
                .strip_bom(true)
                .build(file),
        )
    } else {
        Box::new(file)
    };
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(delim)
        .from_reader(Checked::new(reader, delim));
    let invalid = "Invalid CSV encoding, quoting or size";
    let ascii = label.eq_ignore_ascii_case("ascii") || label.eq_ignore_ascii_case("us-ascii");
    let validate = |record: &csv::StringRecord| {
        if (decode && record.as_slice().contains('\u{fffd}'))
            || (ascii && !record.as_slice().is_ascii())
        {
            Err(invalid)
        } else {
            Ok(())
        }
    };
    let header = csv.headers().map_err(|_| invalid)?;
    validate(header)?;
    let Some(indices) = project(req, &header.iter().collect::<Vec<_>>(), "string", emit)? else {
        return Ok(());
    };
    let mut record = csv::StringRecord::new();
    let mut number = 2;
    while csv.read_record(&mut record).map_err(|e| match e.kind() {
        csv::ErrorKind::UnequalLengths { .. } => format!("Column count differs at row {number}"),
        _ => format!("{invalid} near row {number}"),
    })? {
        validate(&record)?;
        emit(Value::Object(
            req.fields
                .iter()
                .zip(&indices)
                .map(|(name, &i)| (name.clone(), Value::from(&record[i])))
                .collect(),
        ))?;
        number += 1;
    }
    Ok(())
}

fn attr(e: &BytesStart<'_>, key: &str) -> Result<Option<String>> {
    e.try_get_attribute(key)
        .map_err(|_| XML)?
        .map(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .map(|v| v.into_owned())
                .map_err(|_| XML.into())
        })
        .transpose()
}

fn required(e: &BytesStart<'_>, key: &str) -> Result<String> {
    attr(e, key)?.ok_or_else(|| XML.into())
}

// No extraction, external relationships or DTDs. Limit each token before the XML
// parser grows its buffer. Check the expanded size as well as the ZIP directory.
fn xml(
    book: &mut ZipArchive<File>,
    path: &str,
    root: &str,
    limit: u64,
    mut visit: impl FnMut(Event<'_>) -> Result<bool>,
) -> Result<()> {
    let member = book.by_name(path).map_err(|_| XML)?;
    let size = member.size();
    if !member.is_file()
        || member.encrypted()
        || size > limit
        || size > member.compressed_size().saturating_mul(500)
    {
        return Err(LIMIT.into());
    }
    let mut xml = Reader::from_reader(BufReader::new(member).take(0));
    xml.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut seen = false;
    loop {
        buf.clear();
        xml.get_mut().set_limit(1 << 20);
        let event = xml.read_event_into(&mut buf).map_err(|_| XML)?;
        if xml.get_ref().limit() == 0 || xml.buffer_position() > size {
            return Err(LIMIT.into());
        }
        match &event {
            Event::DocType(_) => return Err(XML.into()),
            Event::Start(e) => {
                if depth == 0 {
                    if seen || e.local_name().as_ref() != root {
                        return Err(XML.into());
                    }
                    seen = true;
                }
                depth += 1;
                if depth > 64 {
                    return Err(LIMIT.into());
                }
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or(XML)?,
            Event::Eof if seen && depth == 0 && xml.buffer_position() == size => return Ok(()),
            Event::Eof => return Err(XML.into()),
            _ => {}
        }
        if visit(event)? {
            return Ok(());
        }
    }
}

fn text(event: Event<'_>, out: &mut String) -> Result<()> {
    match event {
        Event::Text(t) => out.push_str(&t.xml_content(XmlVersion::Implicit1_0)),
        Event::CData(t) => out.push_str(&t.xml_content(XmlVersion::Implicit1_0)),
        Event::GeneralRef(r) => out.push(match r.as_ref() {
            "gt" => '>',
            "lt" => '<',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => r.resolve_char_ref().map_err(|_| XML)?.ok_or(XML)?,
        }),
        _ => {}
    }
    if out.len() > MAX_CELL {
        return Err(LIMIT.into());
    }
    Ok(())
}

fn worksheet(book: &mut ZipArchive<File>, entry: &Value) -> Result<(String, bool)> {
    let mut active = 0usize;
    let mut selected = None;
    let mut date1904 = false;
    let mut sheets = Vec::new();
    let name = entry
        .get("sheet")
        .map(|s| s.as_str().ok_or("Invalid sheet name"))
        .transpose()?;
    xml(book, "xl/workbook.xml", "workbook", META, |e| {
        if let Event::Start(e) = e {
            match e.local_name().into_inner() {
                "workbookPr" => {
                    date1904 = matches!(attr(&e, "date1904")?.as_deref(), Some("1" | "true"))
                }
                "workbookView" => {
                    active = attr(&e, "activeTab")?.map_or(Ok(0), |n| n.parse().map_err(|_| XML))?
                }
                "sheet" => {
                    if sheets.len() >= 4096 {
                        return Err(LIMIT.into());
                    }
                    if Some(required(&e, "name")?.as_str()) == name {
                        selected = Some(sheets.len());
                    }
                    // The relationship namespace prefix may differ between producers.
                    let key = e
                        .attributes()
                        .filter_map(|a| a.ok())
                        .find(|a| a.key.local_name().as_ref() == "id")
                        .ok_or(XML)?
                        .normalized_value(XmlVersion::Implicit1_0)
                        .map_err(|_| XML)?
                        .into_owned();
                    sheets.push(key);
                }
                _ => {}
            }
        }
        Ok(false)
    })?;
    let index = if name.is_none() {
        Some(active)
    } else {
        selected
    };
    let id = index
        .and_then(|i| sheets.get(i))
        .ok_or("Worksheet not found")?;
    let mut path = None;
    xml(
        book,
        "xl/_rels/workbook.xml.rels",
        "Relationships",
        META,
        |e| {
            if let Event::Start(e) = e
                && e.local_name().as_ref() == "Relationship"
                && required(&e, "Id")? == *id
            {
                let target = required(&e, "Target")?;
                if path.is_some()
                    || attr(&e, "TargetMode")?.is_some_and(|m| m != "Internal")
                    || target.contains([':', '\\'])
                    || target.split('/').any(|p| p == "..")
                {
                    return Err(XML.into());
                }
                path = Some(if let Some(t) = target.strip_prefix('/') {
                    t.to_owned()
                } else {
                    format!("xl/{target}")
                });
            }
            Ok(false)
        },
    )?;
    Ok((path.ok_or(XML)?, date1904))
}

// Workbooks can refer back to any string. Spill the table past 16 MiB to an
// anonymous temporary file, retaining only fixed-width offsets in memory.
struct Strings {
    values: SpooledTempFile,
    offsets: Vec<u64>,
}

impl Strings {
    fn read(book: &mut ZipArchive<File>) -> Result<Self> {
        let mut table = Self {
            values: spooled_tempfile(16 << 20),
            offsets: vec![0],
        };
        let path = "xl/sharedStrings.xml";
        if book.index_for_name(path).is_none() {
            return Ok(table);
        }
        let mut buffer = String::new();
        let mut collecting = false;
        let mut phonetic = false;
        xml(book, path, "sst", 1 << 30, |e| {
            match e {
                Event::Start(e) => match e.local_name().into_inner() {
                    "rPh" => phonetic = true,
                    "t" => collecting = !phonetic,
                    _ => {}
                },
                Event::End(e) => match e.local_name().into_inner() {
                    "rPh" => phonetic = false,
                    "t" => collecting = false,
                    "si" => {
                        if table.offsets.len() > 4_194_304 {
                            return Err(LIMIT.into());
                        }
                        table
                            .values
                            .write_all(buffer.as_bytes())
                            .map_err(|_| "Cannot stage workbook strings")?;
                        table
                            .offsets
                            .push(table.offsets.last().ok_or(XML)? + buffer.len() as u64);
                        buffer.clear();
                    }
                    _ => {}
                },
                other if collecting => text(other, &mut buffer)?,
                _ => {}
            }
            Ok(false)
        })?;
        Ok(table)
    }

    fn get(&mut self, index: &str) -> Result<String> {
        let index = index.parse::<usize>().map_err(|_| XML)?;
        let &start = self.offsets.get(index).ok_or(XML)?;
        let &end = self.offsets.get(index + 1).ok_or(XML)?;
        self.values.seek(SeekFrom::Start(start)).map_err(|_| XML)?;
        let mut bytes = vec![0; (end - start) as usize];
        self.values.read_exact(&mut bytes).map_err(|_| XML)?;
        String::from_utf8(bytes).map_err(|_| XML.into())
    }
}

// Excel stores calendar values as numbers marked by their cell style.
fn date_styles(book: &mut ZipArchive<File>) -> Result<Vec<bool>> {
    let path = "xl/styles.xml";
    let mut styles = Vec::new();
    if book.index_for_name(path).is_none() {
        return Ok(vec![false]);
    }
    let mut dates = HashSet::new();
    let mut collecting = false;
    xml(book, path, "styleSheet", META, |event| {
        match event {
            Event::Start(e) => match e.local_name().into_inner() {
                "cellXfs" => collecting = true,
                "numFmt" => {
                    let id = required(&e, "numFmtId")?.parse::<u32>().map_err(|_| XML)?;
                    if is_date_format(&required(&e, "formatCode")?) {
                        dates.insert(id);
                    }
                }
                "xf" if collecting => {
                    let id = attr(&e, "numFmtId")?
                        .map_or(Ok(0), |id| id.parse::<u32>().map_err(|_| XML))?;
                    if styles.len() >= 65536 {
                        return Err(LIMIT.into());
                    }
                    styles
                        .push(matches!(id,14..=22|27..=36|45..=47|50..=58) || dates.contains(&id));
                }
                _ => {}
            },
            Event::End(e) if e.local_name().as_ref() == "cellXfs" => collecting = false,
            _ => {}
        }
        Ok(false)
    })?;
    if styles.is_empty() {
        styles.push(false);
    }
    Ok(styles)
}

fn is_date_format(code: &str) -> bool {
    let mut chars = code.chars();
    while let Some(c) = chars.next() {
        match c.to_ascii_lowercase() {
            'y' | 'd' | 'm' | 'h' | 's' => return true,
            ';' => break,
            '"' => {
                chars.by_ref().find(|&v| v == '"');
            }
            '[' => {
                let tag: String = chars.by_ref().take_while(|&v| v != ']').collect();
                if matches!(
                    tag.to_ascii_lowercase().as_str(),
                    "h" | "hh" | "m" | "mm" | "s" | "ss"
                ) {
                    return true;
                }
            }
            '\\' | '_' | '*' => {
                chars.next();
            }
            _ => {}
        }
    }
    false
}

fn serial_date(raw: &str, date1904: bool) -> Result<Value> {
    let serial = raw.parse::<f64>().map_err(|_| XML)?;
    if !(-693593.0..2_958_466.0).contains(&serial) {
        return Err("Invalid worksheet date".into());
    }
    // Excel's 1900 calendar counts the nonexistent 29 February as day 60.
    let origin = if date1904 {
        (1904, 1, 1)
    } else if serial < 60.0 {
        (1899, 12, 31)
    } else {
        (1899, 12, 30)
    };
    let epoch = NaiveDate::from_ymd_opt(origin.0, origin.1, origin.2)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .ok_or(XML)?;
    let value = epoch
        .checked_add_signed(Duration::milliseconds(
            (serial * 86_400_000.0).round() as i64
        ))
        .ok_or(XML)?;
    if (0.0..1.0).contains(&serial) {
        Ok(json!(value.time().to_string()))
    } else {
        Ok(json!(value.format("%Y-%m-%dT%H:%M:%S%.f").to_string()))
    }
}

fn column(reference: &str) -> Result<usize> {
    let end = reference
        .find(|c: char| !c.is_ascii_uppercase())
        .ok_or(XML)?;
    if !(1..=3).contains(&end)
        || reference[end..]
            .parse::<u32>()
            .ok()
            .is_none_or(|row| !(1..=1_048_576).contains(&row))
    {
        return Err(XML.into());
    }
    let i = reference.as_bytes()[..end]
        .iter()
        .fold(0usize, |col, b| col * 26 + usize::from(*b - b'A' + 1));
    if i > MAX_COLS {
        return Err(LIMIT.into());
    }
    Ok(i - 1)
}

#[derive(Default)]
struct Cell {
    kind: String,
    raw: String,
    date: bool,
}

impl Cell {
    fn decode(&mut self, strings: &mut Strings, date1904: bool) -> Result<Value> {
        let raw = std::mem::take(&mut self.raw);
        match self.kind.as_str() {
            "e" => Err(FORMULA.into()),
            "str" | "inlineStr" | "d" => Ok(Value::String(raw)),
            _ if raw.is_empty() => Ok(Value::Null),
            "s" => Ok(Value::String(strings.get(&raw)?)),
            "b" => match raw.as_str() {
                "1" | "true" => Ok(Value::Bool(true)),
                "0" | "false" => Ok(Value::Bool(false)),
                _ => Err(XML.into()),
            },
            "n" | "" if raw.len() > 1024 => Err(LIMIT.into()),
            "n" | "" if self.date => serial_date(&raw, date1904),
            "n" | "" => raw
                .parse::<serde_json::Number>()
                .map(Value::Number)
                .map_err(|_| XML.into()),
            _ => Err("Unsupported worksheet cell type".into()),
        }
    }
}

// Limit the central directory *before* ZIP allocates the entry table. XLSX is
// accepted as a single classic ZIP, with no prepended payload or duplicate names.
fn open_book(mut file: File) -> Result<ZipArchive<File>> {
    const BAD_ZIP: &str = "Expected an XLSX workbook in a standard single-volume ZIP archive";
    let len = file.metadata().map_err(|_| BAD_FILE)?.len();
    let mut tail = vec![0; len.min(65535 + 22 + 20) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64)))
        .map_err(|_| BAD_FILE)?;
    file.read_exact(&mut tail).map_err(|_| BAD_FILE)?;
    let pos = tail
        .windows(4)
        .rposition(|s| s == b"PK\x05\x06")
        .ok_or(BAD_ZIP)?;
    let end = &tail[pos..];
    if end.len() < 22 || (pos >= 20 && &tail[pos - 20..pos - 16] == b"PK\x06\x07") {
        return Err(BAD_ZIP.into());
    }
    let short = |i: usize| usize::from(u16::from_le_bytes([end[i], end[i + 1]]));
    let long = |i: usize| {
        u64::from(u32::from_le_bytes([
            end[i],
            end[i + 1],
            end[i + 2],
            end[i + 3],
        ]))
    };
    let count = short(10);
    let bytes = long(12);
    if count > 16384 || bytes > META {
        return Err(LIMIT.into());
    }
    if count == 0
        || bytes < (count * 46) as u64
        || long(4) != 0
        || short(8) != count
        || short(20) + 22 != end.len()
        || long(16) + bytes + end.len() as u64 != len
    {
        return Err(BAD_ZIP.into());
    }
    let book = ZipArchive::new(file).map_err(|_| BAD_ZIP)?;
    if book.len() != count || book.offset() != 0 || book.central_directory_start() != long(16) {
        return Err(BAD_ZIP.into());
    }
    Ok(book)
}

fn xlsx_rows(file: File, entry: &Value, req: &Request, emit: &mut Emit<'_>) -> Result<()> {
    let mut book = open_book(file)?;
    let (path, date1904) = worksheet(&mut book, entry)?;
    let styles = date_styles(&mut book)?;
    let mut strings = Strings::read(&mut book)?;
    let mut record = Vec::new();
    let mut size = 0;
    let mut headers = None;
    let mut fields: Vec<usize> = Vec::new();
    let mut in_row = false;
    let mut in_cell = false;
    let mut collecting = false;
    let mut phonetic = false;
    let mut cell = Cell::default();
    let mut number = 0_u32;
    xml(&mut book, &path, "worksheet", 4 << 30, |event| {
        match event {
            Event::Start(e) => match e.local_name().into_inner() {
                "row" => {
                    if in_row {
                        return Err(XML.into());
                    }
                    in_row = true;
                    let next = attr(&e, "r")?
                        .map_or(Ok(number + 1), |s| s.parse::<u32>().map_err(|_| XML))?;
                    if next <= number {
                        return Err(XML.into());
                    }
                    if number == 0 && next != 1 {
                        return Err(MISSING.into());
                    }
                    number = next;
                    if number > 1_048_576 {
                        return Err(LIMIT.into());
                    }
                    record.clear();
                    size = 0;
                }
                "c" => {
                    if !in_row || in_cell {
                        return Err(XML.into());
                    }
                    let index = attr(&e, "r")?.map_or(Ok(record.len()), |r| column(&r))?;
                    if index < record.len() || index >= MAX_COLS {
                        return Err(XML.into());
                    }
                    record.resize(index, Value::Null);
                    cell.kind = attr(&e, "t")?.unwrap_or_default();
                    let style =
                        attr(&e, "s")?.map_or(Ok(0), |s| s.parse::<usize>().map_err(|_| XML))?;
                    cell.date = *styles.get(style).ok_or(XML)?;
                    in_cell = true;
                }
                "f" if in_cell => return Err(FORMULA.into()),
                "rPh" => phonetic = true,
                "v" | "t" if in_cell && !phonetic => collecting = true,
                _ => {}
            },
            Event::End(e) => match e.local_name().into_inner() {
                "rPh" => phonetic = false,
                "v" | "t" => collecting = false,
                "c" => {
                    if !in_cell || !in_row {
                        return Err(XML.into());
                    }
                    in_cell = false;
                    let value = cell.decode(&mut strings, date1904)?;
                    size += value.as_str().map_or(16, str::len);
                    if size > MAX_ROW {
                        return Err(LIMIT.into());
                    }
                    record.push(value);
                }
                "row" => {
                    if !in_row || in_cell {
                        return Err(XML.into());
                    }
                    in_row = false;
                    if let Some(width) = headers {
                        if record.iter().all(Value::is_null) {
                            return Ok(false);
                        }
                        if record.len() > width {
                            return Err(format!("Column count differs at row {number}"));
                        }
                        record.resize(width, Value::Null);
                        emit(Value::Object(
                            req.fields
                                .iter()
                                .zip(&fields)
                                .map(|(name, &i)| (name.clone(), record[i].take()))
                                .collect(),
                        ))?;
                    } else {
                        let keys = record
                            .iter()
                            .map(|v| v.as_str().ok_or(MISSING))
                            .collect::<std::result::Result<Vec<_>, _>>()?;
                        headers = Some(keys.len());
                        let Some(indices) = project(req, &keys, "cell", emit)? else {
                            return Ok(true);
                        };
                        fields = indices;
                    }
                }
                _ => {}
            },
            e if collecting => text(e, &mut cell.raw)?,
            _ => {}
        }
        Ok(false)
    })?;
    if headers.is_none() {
        return Err(MISSING.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::{TempDir, tempdir};
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn setup() -> (TempDir, Request) {
        let dir = tempdir().unwrap();
        let req = Request {
            config: json!({"type":"file","entities":{
                "records":{"path":"records.csv","delimiter":";"},
                "items":{"path":"items.xlsx"}
            }}),
            operation: "rows".into(),
            base: dir.path().to_owned(),
            entity: "records".into(),
            fields: vec!["Label".into(), "ID".into()],
            ..Default::default()
        };
        (dir, req)
    }

    fn collect(req: &Request) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        execute(req, &mut |v| {
            rows.push(v);
            Ok(())
        })?;
        Ok(rows)
    }

    #[test]
    fn csv_preserves_record_content_and_projection() {
        let (dir, mut req) = setup();
        let path = dir.path().join("records.csv");
        fs::write(
            &path,
            "\u{feff}ID;Label\r\n001;\"A;B\n\"\"C\"\"\"\r\n\r\n002;\r\n",
        )
        .unwrap();
        req.operation = "list_entities".into();
        assert_eq!(collect(&req).unwrap(), [json!(["items", "records"])]);
        req.operation = "discover".into();
        assert_eq!(
            collect(&req).unwrap(),
            [
                json!({"ID":{"type":"string","label":"ID"},"Label":{"type":"string","label":"Label"}})
            ]
        );
        req.operation = "rows".into();
        let rows = collect(&req).unwrap();
        assert_eq!(
            rows,
            [
                json!({"Label":"A;B\n\"C\"","ID":"001"}),
                json!({"Label":"","ID":"002"})
            ]
        );
        assert_eq!(rows[0].as_object().unwrap().keys().next().unwrap(), "Label");
        fs::write(&path, b"ID;Label\n01;caf\xe9").unwrap();
        assert!(collect(&req).is_err());
        req.config["entities"]["records"]["encoding"] = json!("windows-1252");
        assert_eq!(collect(&req).unwrap()[0]["Label"], "café");
        let body = "\u{feff}ID;Label\n5;東京";
        req.config["entities"]["records"]["encoding"] = json!("utf-16");
        for bytes in [
            body.encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>(),
            body.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(collect(&req).unwrap()[0]["Label"], "東京");
        }
    }

    #[test]
    fn csv_rejects_invalid_shapes_and_stops_on_sink_error() {
        let (dir, req) = setup();
        let path = dir.path().join("records.csv");
        for (bad, why) in [
            ("", "Missing"),
            ("ID;ID", "Duplicate"),
            ("ID;other", "Missing columns"),
            ("ID;Label\n1;hidden;other", "row 2"),
            ("ID;Label\n1;\"hidden", "quoting"),
        ] {
            fs::write(&path, bad).unwrap();
            let error = collect(&req).unwrap_err();
            assert!(error.contains(why) && !error.contains("hidden"), "{error}");
        }
        fs::write(&path, "ID;Label\n1;A\n2;B").unwrap();
        let mut count = 0;
        assert_eq!(
            execute(&req, &mut |_| {
                count += 1;
                Err("stop".into())
            })
            .unwrap_err(),
            "stop"
        );
        assert_eq!(count, 1);
    }

    #[test]
    fn studio_csv_nodes_can_select_tab_separated_text_files() {
        let (dir, mut req) = setup();
        fs::write(dir.path().join("input.tsv"), "ID\tLabel\n001\tExample\n").unwrap();
        let settings = &mut req.config["entities"]["records"];
        settings["path"] = json!("input.tsv");
        settings["delimiter"] = json!("\t");
        assert!(collect(&req).is_err());
        req.config["entities"]["records"]["format"] = json!("csv");
        assert_eq!(
            collect(&req).unwrap(),
            [json!({"ID":"001","Label":"Example"})]
        );
    }

    fn workbook(req: &Request, body: &str) {
        let mut zip = ZipWriter::new(File::create(req.base.join("items.xlsx")).unwrap());
        let worksheet = format!(
            r#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="inlineStr"><is><t>ID</t></is></c><c t="s"><v>0</v></c>
                <c t="str"><v>Flag</v></c><c t="str"><v>Date</v></c></row>
            {body}</sheetData></worksheet>"#
        );
        for (path, data) in [
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="urn:test"><bookViews><workbookView activeTab="1"/></bookViews>
            <sheets><sheet name="Other" r:id="r1"/><sheet name="Items" r:id="r2"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="r1" Target="worksheets/one.xml"/><Relationship Id="r2" Target="/xl/worksheets/two.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/></numFmts><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/sharedStrings.xml",
                r#"<sst><si><t>Label</t></si><si><r><t>One &amp; </t></r><r><t>T&#119;o</t></r><rPh><t>excluded</t></rPh></si></sst>"#,
            ),
            (
                "xl/worksheets/one.xml",
                r#"<worksheet><sheetData><row><c t="str"><v>ID</v></c></row><row><c><v>7</v></c></row></sheetData></worksheet>"#,
            ),
            ("xl/worksheets/two.xml", &worksheet),
        ] {
            zip.start_file(path, SimpleFileOptions::default()).unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn xlsx_reads_active_or_named_sheet_and_sparse_typed_cells() {
        let (_dir, mut req) = setup();
        req.entity = "items".into();
        workbook(
            &req,
            r#"<row><c><v>1</v></c><c t="s"><v>1</v></c><c t="b"><v>1</v></c><c s="1"><v>45292.5</v></c></row>
            <row/><row><c t="inlineStr"><is><t>002</t></is></c><c r="C4" t="b"><v>0</v></c></row>"#,
        );
        req.operation = "discover".into();
        assert_eq!(
            collect(&req).unwrap()[0]["ID"],
            json!({"type":"cell","label":"ID"})
        );
        req.operation = "rows".into();
        req.fields.extend(["Flag".to_string(), "Date".into()]);
        assert_eq!(
            collect(&req).unwrap(),
            [
                json!({"ID":1,"Label":"One & Two","Flag":true,"Date":"2024-01-01T12:00:00"}),
                json!({"ID":"002","Label":null,"Flag":false,"Date":null})
            ]
        );
        req.config["entities"]["items"]["sheet"] = json!("Other");
        assert!(collect(&req).unwrap_err().contains("Missing columns"));
        req.fields = vec!["ID".to_string()];
        assert_eq!(collect(&req).unwrap(), [json!({"ID":7})]);
        req.config["entities"]["items"]["sheet"] = json!("Absent");
        assert!(collect(&req).unwrap_err().contains("Worksheet not found"));
    }

    #[test]
    fn xlsx_rejects_unselected_formulas_errors_and_malformed_records() {
        let (_dir, mut req) = setup();
        req.entity = "items".into();
        req.fields = vec!["ID".to_string()];
        for bad in [
            r#"<c><f>hidden</f><v>2</v></c>"#,
            r#"<c t="e"><v>hidden</v></c>"#,
        ] {
            workbook(&req, &format!("<row><c><v>1</v></c>{bad}</row>"));
            let error = collect(&req).unwrap_err();
            assert!(error.contains("formula") && !error.contains("hidden"));
        }
        for bad in [
            r#"<c r="ZZZ1"/>"#,
            r#"<c t="s"><v>42</v></c>"#,
            r#"<c r="E2"><v>1</v></c>"#,
            "<c>",
        ] {
            workbook(&req, &format!("<row>{bad}</row>"));
            assert!(collect(&req).is_err());
        }
    }

    #[test]
    fn xlsx_bounds_index_and_rejects_misplaced_headers() {
        let (dir, mut req) = setup();
        req.entity = "items".into();
        workbook(&req, r#"<row r="1"><c><v>1</v></c></row>"#);
        assert!(collect(&req).is_err());
        let path = dir.path().join("items.xlsx");
        let mut data = fs::read(&path).unwrap();
        let trailer = data.len() - 22;
        data[trailer + 10..trailer + 12].copy_from_slice(&u16::MAX.to_le_bytes());
        fs::write(&path, data).unwrap();
        assert_eq!(collect(&req).unwrap_err(), LIMIT);
        assert_eq!(serial_date("1", true).unwrap(), "1904-01-02T00:00:00");
        assert_eq!(serial_date("61", false).unwrap(), "1900-03-01T00:00:00");
    }
}
