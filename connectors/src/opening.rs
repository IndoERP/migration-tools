//! Deterministic opening balances, stock and outstanding orders from normalized
//! CSVs. Keep row identities and sorting on private temporary disk. Never use
//! floating point or SQL numeric coercion for accounting values.
use chrono::NaiveDate;
use erp_flow_core::strict_csv::Checked;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

type Result<T> = std::result::Result<T, &'static str>;
type Companies = BTreeMap<String, Option<NaiveDate>>;
type Progress<'a> = dyn FnMut(&str, u64) + 'a;
const COMPANY: &str =
    "Select an opening company with a unique source and target and an ISO cutoff.";
const INPUT: &str = "Check the opening CSV files, headings, dates and row widths.";
const SAME: &str = "Opening source changed. Review the frozen input files.";
const PATH: &str = "Use relative opening paths inside the profile folder without symbolic links.";
const OUTPUT: &str = "Cannot write the private opening bundle.";
const CONFLICT: &str = "The existing opening bundle differs. Review the original files.";
const STORE: &str = "Cannot stage opening rows on private temporary disk.";
const NUMBER: &str = "Invalid decimal or precision exceeds the exact opening range.";

// Decimal scales are significant in the immutable CSV contract. Reject
// unrepresentable inputs and intermediate sums instead of rounding.
#[derive(Default, Clone, Copy)]
struct Amount(i128, i32);
impl Amount {
    fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        if raw.len() > 128 {
            return Err(NUMBER);
        }
        let (s, exp) = match raw.split_once(['e', 'E']) {
            Some((s, e)) => (s, e.parse::<i32>().map_err(|_| NUMBER)?),
            None => (raw, 0),
        };
        let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
        let (whole, frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        if whole.is_empty() && frac.is_empty() {
            return Err(NUMBER);
        }
        let scale = (frac.len() as i32)
            .checked_sub(exp)
            .filter(|s| (-38..=38).contains(s))
            .ok_or(NUMBER)?;
        let mut n = 0_i128;
        for digit in whole.bytes().chain(frac.bytes()) {
            if !digit.is_ascii_digit() {
                return Err(NUMBER);
            }
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add((digit - b'0') as i128))
                .ok_or(NUMBER)?;
        }
        Ok(Self(if s.starts_with('-') { -n } else { n }, scale))
    }
    fn add(self, rhs: Self) -> Result<Self> {
        let scale = self.1.max(rhs.1);
        let align = |v: Self| {
            if v.0 == 0 {
                Ok(0)
            } else {
                10_i128
                    .checked_pow((scale - v.1) as u32)
                    .and_then(|m| v.0.checked_mul(m))
                    .ok_or(NUMBER)
            }
        };
        let n = align(self)?
            .checked_add(align(rhs)?)
            .filter(|n| *n != i128::MIN)
            .ok_or(NUMBER)?;
        Ok(Self(n, scale))
    }
    fn neg(self) -> Self {
        Self(-self.0, self.1)
    }
}
impl std::fmt::Display for Amount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.1 == 0 {
            return write!(f, "{}", self.0);
        }
        if self.0 < 0 {
            f.write_str("-")?;
        }
        let digits = self.0.unsigned_abs().to_string();
        let adjusted = digits.len() as i32 - self.1 - 1;
        if self.1 < 0 || adjusted < -6 {
            f.write_str(&digits[..1])?;
            if digits.len() > 1 {
                write!(f, ".{}", &digits[1..])?;
            }
            write!(f, "E{adjusted:+}")
        } else if adjusted < 0 {
            write!(f, "0.{}{}", "0".repeat((-adjusted - 1) as usize), digits)
        } else {
            let split = adjusted as usize + 1;
            write!(f, "{}.{}", &digits[..split], &digits[split..])
        }
    }
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Opening preparation cancelled.");
    }
    Ok(())
}

fn day(raw: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| INPUT)
}

fn companies(config: &Value, target: Option<u64>) -> Result<Companies> {
    let mut companies = Companies::new();
    let mut targets = BTreeSet::new();
    for c in config["companies"].as_array().ok_or(COMPANY)? {
        let code = match &c["source"] {
            Value::String(s) if !s.trim().is_empty() => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return Err(COMPANY),
        };
        let id = c["target"].as_u64().filter(|n| *n > 0).ok_or(COMPANY)?;
        let cutoff = match c["mode"].as_str() {
            Some("opening") if target.is_none_or(|v| v == id) => {
                Some(day(c["cutoff"].as_str().ok_or(COMPANY)?).map_err(|_| COMPANY)?)
            }
            Some("opening" | "native") => None,
            _ => return Err(COMPANY),
        };
        if companies.insert(code, cutoff).is_some() || !targets.insert(id) {
            return Err(COMPANY);
        }
    }
    if !companies.values().any(Option::is_some) {
        return Err(COMPANY);
    }
    Ok(companies)
}

fn resolve(base: &Path, raw: &Value, output: bool) -> Result<PathBuf> {
    let relative = raw
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains(['\\', ':', '\0']))
        .ok_or(PATH)?;
    let parts = Path::new(relative).components();
    if !parts
        .clone()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(PATH);
    }
    let mut parts = parts.peekable();
    let mut path = base.to_owned();
    while let Some(part) = parts.next() {
        path.push(part);
        let dir = output || parts.peek().is_some();
        match path.symlink_metadata() {
            Ok(m) if plain(&m) && ((dir && m.is_dir()) || (!dir && m.is_file())) => {}
            Err(e) if output && e.kind() == std::io::ErrorKind::NotFound => {
                let mut b = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    b.mode(0o700);
                }
                b.create(&path).map_err(|_| OUTPUT)?;
            }
            _ => return Err(PATH),
        }
    }
    Ok(path)
}

fn plain(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points can also redirect a path.
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !metadata.is_symlink()
}

#[derive(PartialEq, Eq)]
struct Stamp {
    bytes: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: std::time::SystemTime,
}

fn stamp(m: fs::Metadata) -> Result<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    if !m.is_file() || !plain(&m) {
        return Err(PATH);
    }
    Ok(Stamp {
        bytes: m.len(),
        modified: m.modified().map_err(|_| INPUT)?,
        #[cfg(unix)]
        identity: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        #[cfg(windows)]
        created: m.created().map_err(|_| INPUT)?,
    })
}

struct Source {
    file: File,
    name: &'static str,
    original: Stamp,
}

impl Source {
    fn open(base: &Path, settings: &Value, name: &'static str) -> Result<Self> {
        let path = resolve(base, &settings[name], false)?;
        let original = stamp(path.symlink_metadata().map_err(|_| INPUT)?)?;
        let file = File::open(path).map_err(|_| INPUT)?;
        if stamp(file.metadata().map_err(|_| INPUT)?)? != original {
            return Err(SAME);
        }
        Ok(Self {
            file,
            name,
            original,
        })
    }

    fn verify(&self, base: &Path, settings: &Value) -> Result<()> {
        let path = resolve(base, &settings[self.name], false)?;
        if stamp(path.symlink_metadata().map_err(|_| SAME)?)? != self.original
            || stamp(self.file.metadata().map_err(|_| SAME)?)? != self.original
        {
            return Err(SAME);
        }
        Ok(())
    }
}

struct Inputs<'a> {
    companies: &'a Companies,
    db: &'a Connection,
    cancel: &'a AtomicBool,
    progress: &'a mut Progress<'a>,
}

impl Inputs<'_> {
    fn read(
        &mut self,
        source: &Source,
        fields: &str,
        mut stage: impl FnMut(&[&str]) -> Result<()>,
    ) -> Result<()> {
        let kind = source.name;
        (self.progress)(kind, 0);
        check(self.cancel)?;
        let mut csv = csv::ReaderBuilder::new()
            .buffer_capacity(128 * 1024)
            .from_reader(Checked::new(&source.file, b','));
        let header = csv.headers().map_err(|_| INPUT)?;
        if header.iter().collect::<BTreeSet<_>>().len() != header.len() {
            return Err(INPUT);
        }
        let indexes = fields
            .split(',')
            .map(|s| header.iter().position(|h| h == s).ok_or(INPUT))
            .collect::<Result<Vec<_>>>()?;
        if indexes.len() > 13 {
            return Err(INPUT);
        }
        self.db.execute("DELETE FROM seen", []).map_err(|_| STORE)?;
        let mut seen = self
            .db
            .prepare("INSERT OR IGNORE INTO seen VALUES(?1,?2)")
            .map_err(|_| STORE)?;
        let mut row = csv::StringRecord::new();
        let mut n = 0;
        while csv.read_record(&mut row).map_err(|_| INPUT)? {
            check(self.cancel)?;
            n += 1;
            if n % 4096 == 0 {
                (self.progress)(kind, n);
            }
            // All three tables have at most 13 normalized columns.
            let mut values = [""; 13];
            for (field, &index) in values.iter_mut().zip(&indexes) {
                *field = &row[index];
            }
            let [id, company, date, ..] = values;
            let cutoff = self.companies.get(company).ok_or(COMPANY)?;
            if id.is_empty() || seen.execute([company, id]).map_err(|_| STORE)? != 1 {
                return Err("Opening input has an empty or duplicate company record key.");
            }
            if let Some(limit) = cutoff
                && day(date)? <= *limit
            {
                stage(&values[..indexes.len()])?;
            }
        }
        (self.progress)(kind, n);
        Ok(())
    }

    fn stage(&mut self, inputs: &[Source; 3]) -> Result<()> {
        let mut ledger = self
            .db
            .prepare("INSERT INTO ledger VALUES(?,?,?,?,?,?,?,?,?)")
            .map_err(|_| STORE)?;
        let fields = "id,company,date,document,account,partner,open_item,due,currency,debit,credit,amount_currency";
        self.read(&inputs[0], fields, |r| {
            let debit = Amount::parse(r[9])?;
            let credit = Amount::parse(r[10])?;
            if debit.0 < 0 || credit.0 < 0 || (debit.0 > 0 && credit.0 > 0) {
                return Err("Invalid debit and credit pair.");
            }
            if r[3].is_empty()
                || r[4].is_empty()
                || r[8].is_empty()
                || (!r[6].is_empty() && r[5].is_empty())
            {
                return Err("Missing journal document, account, currency or open-item partner.");
            }
            let net = debit.add(credit.neg())?;
            Amount::parse(r[11])?;
            ledger
                .execute(params![
                    r[1],
                    r[4],
                    r[5],
                    r[6],
                    r[7],
                    r[8],
                    r[3],
                    net.to_string(),
                    r[11]
                ])
                .map_err(|_| STORE)?;
            Ok(())
        })?;
        groups(
            self.db,
            "SELECT company,doc,net,'0' FROM ledger ORDER BY 1,2",
            self.cancel,
            |_, net, _| {
                if net.0 != 0 {
                    return Err("Unbalanced source journal within a company.");
                }
                Ok(())
            },
        )?;

        let mut stock = self
            .db
            .prepare("INSERT INTO stock VALUES(?,?,?,?,?,?,?,?)")
            .map_err(|_| STORE)?;
        self.read(
            &inputs[1],
            "id,company,date,product,location,lot,tracking,unit,quantity,value",
            |r| {
                if !matches!(r[6], "none" | "lot" | "serial")
                    || r[3].is_empty()
                    || r[4].is_empty()
                    || r[7].is_empty()
                    || (r[6] != "none" && r[5].is_empty())
                {
                    return Err("Check product, location, unit and required lots or serials.");
                }
                stock
                    .execute([r[1], r[3], r[4], r[5], r[6], r[7], r[8], r[9]])
                    .map_err(|_| STORE)?;
                Ok(())
            },
        )?;
        let mut headers = self
            .db
            .prepare(
                "INSERT INTO headers VALUES(?,?,?,?,?,?)
             ON CONFLICT(company,kind,doc) DO UPDATE SET day=excluded.day
             WHERE partner=excluded.partner AND currency=excluded.currency AND day=excluded.day",
            )
            .map_err(|_| STORE)?;
        let mut orders = self
            .db
            .prepare("INSERT INTO orders VALUES(?,?,?,?,?,?,?,?,?,?,?)")
            .map_err(|_| STORE)?;
        let fields = "id,company,date,kind,document,product,partner,currency,unit,ordered,fulfilled,invoiced,unit_price";
        self.read(&inputs[2], fields, |r| {
            let ordered = Amount::parse(r[9])?;
            let fulfilled = Amount::parse(r[10])?;
            let invoiced = Amount::parse(r[11])?;
            let remaining = ordered.add(fulfilled.neg())?;
            let unbilled = ordered.add(invoiced.neg())?;
            if !matches!(r[3], "sale" | "purchase")
                || [ordered, fulfilled, invoiced, remaining, unbilled]
                    .iter()
                    .any(|n| n.0 < 0)
            {
                return Err("Invalid order type, return or over-fulfilment.");
            }
            if r[4..9].contains(&"") {
                return Err("Incomplete order header or item.");
            }
            if remaining.0 != 0 || unbilled.0 != 0 {
                if headers
                    .execute([r[1], r[3], r[4], r[6], r[7], r[2]])
                    .map_err(|_| STORE)?
                    != 1
                {
                    return Err("Inconsistent order partner, currency or date.");
                }
                orders
                    .execute(params![
                        r[1],
                        r[0],
                        r[3],
                        r[4],
                        r[5],
                        r[6],
                        r[7],
                        r[8],
                        remaining.to_string(),
                        unbilled.to_string(),
                        Amount::parse(r[12])?.to_string()
                    ])
                    .map_err(|_| STORE)?;
            }
            Ok(())
        })
    }
}

// SQLite provides the disk-backed sort only. Sum monetary columns as exact
// decimals in one pass, retaining a single key and its two totals.
fn rows(
    db: &Connection,
    sql: &str,
    cancel: &AtomicBool,
    mut emit: impl FnMut(&[&str]) -> Result<()>,
) -> Result<()> {
    check(cancel)?;
    let mut stmt = db.prepare(sql).map_err(|_| STORE)?;
    let count = stmt.column_count();
    if count > 11 {
        return Err(STORE);
    }
    let mut query = stmt.query([]).map_err(|_| STORE)?;
    while let Some(row) = query.next().map_err(|_| STORE)? {
        check(cancel)?;
        let mut fields = [""; 11];
        for (i, field) in fields[..count].iter_mut().enumerate() {
            *field = row
                .get_ref(i)
                .map_err(|_| STORE)?
                .as_str()
                .map_err(|_| STORE)?;
        }
        emit(&fields[..count])?;
    }
    Ok(())
}

fn groups(
    db: &Connection,
    sql: &str,
    cancel: &AtomicBool,
    mut emit: impl FnMut(&[String], Amount, Amount) -> Result<()>,
) -> Result<()> {
    let mut key = Vec::<String>::new();
    let mut x = Amount::default();
    let mut y = Amount::default();
    rows(db, sql, cancel, |row| {
        let [prefix @ .., a, b] = row else {
            return Err(STORE);
        };
        let a = Amount::parse(a)?;
        let b = Amount::parse(b)?;
        if key != prefix {
            if !key.is_empty() {
                emit(&key, x, y)?;
            }
            if key.is_empty() {
                key = prefix.iter().map(|s| s.to_string()).collect();
            } else {
                for (owned, raw) in key.iter_mut().zip(prefix) {
                    owned.clear();
                    owned.push_str(raw);
                }
            }
            x = Amount::default();
            y = Amount::default();
        }
        x = x.add(a)?;
        y = y.add(b)?;
        Ok(())
    })?;
    if !key.is_empty() {
        emit(&key, x, y)?;
    }
    Ok(())
}

fn key(fields: &[String]) -> Result<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, fields).map_err(|_| OUTPUT)?;
    Ok(format!("{:x}", hash.finalize()))
}

struct Table {
    name: &'static str,
    csv: csv::Writer<File>,
    count: u64,
}
impl Table {
    fn new(dir: &Path, name: &'static str, headers: &str) -> Result<Self> {
        let mut opts = File::options();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(dir.join(format!("{name}.csv")))
            .map_err(|_| OUTPUT)?;
        let mut csv = csv::WriterBuilder::new()
            .buffer_capacity(128 * 1024)
            .terminator(csv::Terminator::CRLF)
            .from_writer(file);
        csv.write_record(headers.split(',')).map_err(|_| OUTPUT)?;
        Ok(Self {
            name,
            csv,
            count: 0,
        })
    }
    fn push(&mut self, data: &[&str]) -> Result<()> {
        self.csv.write_record(data).map_err(|_| OUTPUT)?;
        self.count += 1;
        Ok(())
    }
    fn finish(self) -> Result<(&'static str, u64)> {
        self.csv
            .into_inner()
            .map_err(|_| OUTPUT)?
            .sync_all()
            .map_err(|_| OUTPUT)?;
        Ok((self.name, self.count))
    }
}

fn export(
    db: &Connection,
    dir: &Path,
    companies: &Companies,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> Result<BTreeMap<&'static str, u64>> {
    let mut counts = BTreeMap::new();
    let mut finish = |table: Table| -> Result<()> {
        let (name, count) = table.finish()?;
        counts.insert(name, count);
        progress("publish", counts.len() as u64);
        check(cancel)
    };
    let mut lines = Table::new(
        dir,
        "opening_lines",
        "id,entry,company,account,partner,open_item,due,currency,debit,credit,balance,amount_currency",
    )?;
    let mut entries = Table::new(dir, "opening_entries", "id,company,date,reference")?;
    let mut previous = String::new();
    groups(
        db,
        "SELECT company,account,partner,item,due,currency,net,foreign_amount FROM ledger ORDER BY 1,2,3,4,5,6",
        cancel,
        |k, net, foreign| {
            if net.0 == 0 && foreign.0 == 0 {
                return Ok(());
            }
            if previous != k[0] {
                let date = companies[&k[0]].ok_or(COMPANY)?;
                entries.push(&[
                    "opening",
                    &k[0],
                    &date.to_string(),
                    "Migration opening balance",
                ])?;
                previous.clone_from(&k[0]);
            }
            let debit = if net.0 >= 0 {
                net.to_string()
            } else {
                "0".into()
            };
            let credit = if net.0 <= 0 {
                net.neg().to_string()
            } else {
                "0".into()
            };
            lines.push(&[
                &key(k)?,
                "opening",
                &k[0],
                &k[1],
                &k[2],
                &k[3],
                &k[4],
                &k[5],
                &debit,
                &credit,
                &net.to_string(),
                &foreign.to_string(),
            ])
        },
    )?;
    finish(entries)?;
    finish(lines)?;
    let mut stock = Table::new(
        dir,
        "opening_stock",
        "id,company,product,location,lot,tracking,unit,quantity,value",
    )?;
    let mut serial = db
        .prepare("INSERT OR IGNORE INTO serials VALUES(?,?,?)")
        .map_err(|_| STORE)?;
    groups(
        db,
        "SELECT company,product,location,lot,tracking,unit,qty,amount FROM stock ORDER BY 1,2,3,4,5,6",
        cancel,
        |k, qty, value| {
            if qty.0 < 0 {
                return Err("Negative opening stock balance.");
            }
            if k[4] == "serial" && qty.0 != 0 {
                if qty.add(Amount(-1, 0))?.0 != 0 {
                    return Err("Serial stock must be zero or one.");
                }
                if serial.execute([&k[0], &k[1], &k[3]]).map_err(|_| STORE)? != 1 {
                    return Err("Serial has stock in multiple locations.");
                }
            }
            if qty.0 != 0 || value.0 != 0 {
                stock.push(&[
                    &key(k)?,
                    &k[0],
                    &k[1],
                    &k[2],
                    &k[3],
                    &k[4],
                    &k[5],
                    &qty.to_string(),
                    &value.to_string(),
                ])?;
            }
            Ok(())
        },
    )?;
    finish(stock)?;
    let mut orders = Table::new(
        dir,
        "open_orders",
        "company,id,kind,document,product,partner,currency,unit,to_fulfil,to_invoice,unit_price",
    )?;
    rows(
        db,
        "SELECT * FROM orders ORDER BY company,id",
        cancel,
        |row| orders.push(row),
    )?;
    finish(orders)?;
    let mut sales = Table::new(
        dir,
        "open_sale_headers",
        "company,document,partner,currency,date",
    )?;
    let mut purchases = Table::new(
        dir,
        "open_purchase_headers",
        "company,document,partner,currency,date",
    )?;
    rows(
        db,
        "SELECT company,kind,doc,partner,currency,day FROM headers ORDER BY company,kind,doc",
        cancel,
        |r| {
            let table = if r[1] == "sale" {
                &mut sales
            } else {
                &mut purchases
            };
            table.push(&[r[0], r[2], r[3], r[4], &format!("{} 00:00:00", r[5])])
        },
    )?;
    finish(sales)?;
    finish(purchases)?;
    Ok(counts)
}

fn digest(dir: &Path, tables: &BTreeMap<&str, u64>, cancel: &AtomicBool) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    for name in tables.keys() {
        let path = dir.join(format!("{name}.csv"));
        if !path
            .symlink_metadata()
            .is_ok_and(|m| plain(&m) && m.is_file())
        {
            return Err(CONFLICT);
        }
        let mut file = File::open(path).map_err(|_| CONFLICT)?;
        let mut data = Sha256::new();
        loop {
            check(cancel)?;
            let n = file.read(&mut buf).map_err(|_| CONFLICT)?;
            if n == 0 {
                break;
            }
            data.update(&buf[..n]);
        }
        hash.update(name.as_bytes());
        hash.update(data.finalize());
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// Produce the six opening tables locally from a resolved profile. Every input
/// is relative to the selected folder. The result contains only counts and
/// the immutable directory path. No credentials or network calls are needed.
pub fn prepare_opening(
    config: &Value,
    base: &Path,
    company: Option<u64>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(&str, u64),
) -> std::result::Result<Value, String> {
    check(cancel)?;
    let companies = companies(config, company)?;
    let settings = &config["opening_inputs"];
    let base = base.canonicalize().map_err(|_| PATH)?;
    base.to_str().ok_or(PATH)?;
    // Pin all three files before the first callback. Never open a replacement
    // between stages and compare both handles and names before publication.
    let sources = [
        Source::open(&base, settings, "ledger")?,
        Source::open(&base, settings, "stock")?,
        Source::open(&base, settings, "orders")?,
    ];
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let scratch = builder.prefix(".opening-").tempdir().map_err(|_| STORE)?;
    let db = Connection::open(scratch.path().join("stage.sqlite")).map_err(|_| STORE)?;
    // A new disposable database per run. Never reuse a checkpoint or target.
    db.execute_batch(
        "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA cache_size=-32768;
        PRAGMA temp_store=FILE;
        BEGIN;
        CREATE TABLE seen(company,id,PRIMARY KEY(company,id)) WITHOUT ROWID;
        CREATE TABLE ledger(company,account,partner,item,due,currency,doc,net,foreign_amount);
        CREATE TABLE stock(company,product,location,lot,tracking,unit,qty,amount);
        CREATE TABLE serials(company,product,lot,PRIMARY KEY(company,product,lot)) WITHOUT ROWID;
        CREATE TABLE orders(company,id,kind,doc,product,partner,currency,unit,remaining,unbilled,price);
        CREATE TABLE headers(company,kind,doc,partner,currency,day,PRIMARY KEY(company,kind,doc)) WITHOUT ROWID;
        ",
    )
    .map_err(|_| STORE)?;
    Inputs {
        companies: &companies,
        db: &db,
        cancel,
        progress: &mut progress,
    }
    .stage(&sources)?;
    check(cancel)?;
    progress("publish", 0);
    let stage = builder.tempdir_in(&base).map_err(|_| OUTPUT)?;
    let tables = export(&db, stage.path(), &companies, cancel, &mut progress)?;
    drop(db);
    scratch.close().map_err(|_| STORE)?;
    let hash = digest(stage.path(), &tables, cancel)?;
    for source in &sources {
        source.verify(&base, settings)?;
    }
    check(cancel)?;
    let root = resolve(&base, &settings["output"], true)?;
    let final_dir = root.join(&hash);
    match final_dir.symlink_metadata() {
        Ok(m) if plain(&m) && m.is_dir() && digest(&final_dir, &tables, cancel)? == hash => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            check(cancel)?;
            fs::rename(stage.path(), &final_dir).map_err(|_| OUTPUT)?;
            let _ = stage.keep();
        }
        _ => return Err(CONFLICT.into()),
    }
    Ok(
        json!({"version":1,"ok":true,"operation":"prepare-opening","directory":final_dir,"tables":tables}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const LEDGER: &str = include_str!("../../examples/cutover/ledger.csv");
    const ORDERS: &str = include_str!("../../examples/cutover/orders.csv");
    const STOCK: &str = include_str!("../../examples/cutover/stock.csv");

    fn sample() -> (Value, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in [("orders", ORDERS), ("stock", STOCK), ("ledger", LEDGER)] {
            fs::write(dir.path().join(format!("{name}.csv")), data).unwrap();
        }
        (
            json!({"companies":[{"mode":"opening","source":"NORTH","target":1,"cutoff":"2026-06-30"},{"mode":"native","source":"SOUTH","target":2,"cutoff":"2026-06-30"}],
            "opening_inputs":{"ledger":"ledger.csv","stock":"stock.csv","orders":"orders.csv","output":"out/bundle"}}),
            dir,
        )
    }
    fn run(cfg: &Value, dir: &Path) -> std::result::Result<Value, String> {
        prepare_opening(cfg, dir, None, &AtomicBool::new(false), |_, _| {})
    }
    #[test]
    fn six_csv_files_match_the_original_operator_and_reopening_checks_integrity() {
        let (cfg, dir) = sample();
        let mut stages = BTreeMap::new();
        let result = prepare_opening(
            &cfg,
            dir.path(),
            Some(1),
            &AtomicBool::new(false),
            |s, n| {
                stages.insert(s.to_owned(), n);
            },
        )
        .unwrap();
        assert_eq!(
            (
                stages["ledger"],
                stages["stock"],
                stages["orders"],
                stages["publish"]
            ),
            (8, 4, 2, 6)
        );
        assert_eq!(
            result["tables"],
            json!({"opening_entries":1,"opening_lines":5,"opening_stock":2,"open_orders":2,"open_sale_headers":1,"open_purchase_headers":1})
        );
        let bundle = Path::new(result["directory"].as_str().unwrap());
        // Reference digest from the normalized cutover example. It commits to
        // the ordered file names and all six SHA-256 digests, including CRLF.
        assert!(
            bundle.ends_with("fb7b27fcb8202b95a9b63ce47de477f67a2553885c0ba8d2025dcc1899039999")
        );
        assert_eq!(run(&cfg, dir.path()).unwrap(), result);
        fs::write(bundle.join("open_orders.csv"), "changed").unwrap();
        assert_eq!(run(&cfg, dir.path()).unwrap_err(), CONFLICT);
        assert_eq!(
            fs::read_to_string(bundle.join("open_orders.csv")).unwrap(),
            "changed"
        );
    }
    #[test]
    fn synthetic_operator_parity_with_unicode_quoted_keys_and_scaled_amounts() {
        let (cfg, dir) = sample();
        fs::write(
            dir.path().join("ledger.csv"),
            LEDGER
                .replace("100,0,100", "100.00,0,100.500")
                .replace("0,100,-100", "0,100.00,-100.500")
                .replace(",110,71", ",\"A,Ł\",71"),
        )
        .unwrap();
        fs::write(
            dir.path().join("stock.csv"),
            STOCK.replace("-2,-20", "-2.00,-20.000"),
        )
        .unwrap();
        fs::write(
            dir.path().join("orders.csv"),
            ORDERS.replace("10,4,4,10", "10.00,4.0010,4,1.23e-9"),
        )
        .unwrap();
        let result = run(&cfg, dir.path()).unwrap();
        assert!(
            Path::new(result["directory"].as_str().unwrap())
                .ends_with("b6b34a94d1a0964038a30c6f11b5694aa8b95093adba680e0ba8750e51a2d0b6")
        );
    }

    #[test]
    fn exact_decimals_preserve_scale_and_fail_closed_on_overflow() {
        let n = |s| Amount::parse(s).unwrap();
        assert_eq!(
            n("9007199254740993.01")
                .add(n("-0.005"))
                .unwrap()
                .to_string(),
            "9007199254740993.005"
        );
        assert_eq!(n("1.200").add(n("-1.2")).unwrap().to_string(), "0.000");
        assert_eq!(n("1.20e-7").to_string(), "1.20E-7");
        for s in ["NaN", "Inf", "1e500", "a", ".", "-", "1..1"] {
            assert!(Amount::parse(s).is_err());
        }
        assert!(n("1e38").add(n("0.01")).is_err());
    }
    #[test]
    fn no_output_after_invalid_source_or_inconsistent_scope() {
        let cases = [
            (
                "ledger",
                LEDGER.replace("100,0,100", "99,0,100"),
                "Unbalanced",
            ),
            ("ledger", LEDGER.replace("100,0,100", "100,1,100"), "debit"),
            (
                "ledger",
                LEDGER.replace("110,71,INV-A", "110,,INV-A"),
                "open-item",
            ),
            ("ledger", LEDGER.replace("1,NORTH", "2,NORTH"), "duplicate"),
            ("ledger", LEDGER.replace("SOUTH", "PRIVATE"), "company"),
            (
                "stock",
                STOCK.replace("serial,11,1,0", "serial,11,0.5,0"),
                "Serial",
            ),
            (
                "stock",
                format!(
                    "{}\n5,NORTH,2026-06-21,22,32,42,serial,11,1,0\n",
                    STOCK.trim_end()
                ),
                "multiple locations",
            ),
            (
                "orders",
                ORDERS.replace("10,4,4,10", "10,12,4,10"),
                "fulfilment",
            ),
            (
                "orders",
                format!(
                    "{}\n3,NORTH,2026-06-10,sale,SO-0001,21,72,1,11,10,4,4,10\n",
                    ORDERS.trim_end()
                ),
                "Inconsistent",
            ),
        ];
        for (name, data, reason) in cases {
            let (cfg, dir) = sample();
            fs::write(dir.path().join(format!("{name}.csv")), data).unwrap();
            let err = run(&cfg, dir.path()).unwrap_err();
            assert!(!err.contains("PRIVATE"));
            assert!(err.contains(reason), "{err}");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        }
    }
    #[test]
    fn cancellation_or_input_drift_removes_staging_files() {
        for stop in [true, false] {
            let (cfg, dir) = sample();
            let cancel = AtomicBool::new(false);
            let result = prepare_opening(&cfg, dir.path(), None, &cancel, |s, n| {
                if s == "publish" && n == 1 {
                    if stop {
                        cancel.store(true, Ordering::Relaxed);
                    } else {
                        fs::write(dir.path().join("orders.csv"), "changed").unwrap();
                    }
                }
            });
            assert!(result.is_err());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        }
    }
    #[test]
    #[cfg(unix)]
    fn replacing_a_future_input_with_an_equal_size_and_time_stops_publication() {
        let (cfg, dir) = sample();
        let orders = dir.path().join("orders.csv");
        let original = orders.metadata().unwrap().modified().unwrap();
        let result = prepare_opening(&cfg, dir.path(), None, &AtomicBool::new(false), |s, n| {
            if s == "ledger" && n == 0 {
                let replacement = dir.path().join("replacement.csv");
                fs::write(&replacement, ORDERS.replace("10,4,4,10", "10,5,5,10")).unwrap();
                File::options()
                    .write(true)
                    .open(&replacement)
                    .unwrap()
                    .set_modified(original)
                    .unwrap();
                fs::rename(replacement, &orders).unwrap();
            }
        });
        assert_eq!(result.unwrap_err(), SAME);
        assert!(!dir.path().join("out").exists());
    }

    #[test]
    fn paths_cannot_leave_the_profile_folder() {
        for field in ["ledger", "output"] {
            let (mut cfg, dir) = sample();
            cfg["opening_inputs"][field] = json!("../outside");
            assert_eq!(run(&cfg, dir.path()).unwrap_err(), PATH);
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
                cfg["opening_inputs"][field] = json!("link/ledger.csv");
                assert_eq!(run(&cfg, dir.path()).unwrap_err(), PATH);
            }
        }
    }
}
