//! Resolve columns and pre-hash the identity prefix once per workflow.
//! Reuse input, result and hex buffers for every record.
use super::*;
use csv::StringRecord;
use erp_flow_core::strict_csv::Checked;
use std::io::Write;

struct Identity(Sha256);
impl Identity {
    fn new(r: &Recipe, alias: &str) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"[");
        for name in [&r.source_id, &r.source_company, alias] {
            serde_json::to_writer(&mut hash, name).expect("hash accepts string");
            hash.update(b",");
        }
        Self(hash)
    }
    fn xid<'a>(
        &self,
        keys: impl Iterator<Item = &'a str>,
        buf: &mut Vec<u8>,
    ) -> Result<(), String> {
        let mut hash = self.0.clone();
        hash.update(b"[");
        for (i, part) in keys.enumerate() {
            if part.trim().is_empty() {
                return Err("Empty source record key.".into());
            }
            if i > 0 {
                hash.update(b",");
            }
            serde_json::to_writer(&mut hash, part).expect("hash accepts string");
        }
        hash.update(b"]]");
        buf.clear();
        buf.extend_from_slice(b"__import__.mig_");
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for b in hash.finalize() {
            buf.push(HEX[(b >> 4) as usize]);
            buf.push(HEX[(b & 15) as usize]);
        }
        Ok(())
    }
}

// Hash exactly the bytes accepted by the file instead of reading the
// complete packet a second time just to produce a preview fingerprint.
struct Sink(File, Sha256);
impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(b)?;
        self.1.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

pub(super) fn compile(
    r: &Recipe,
    dir: &Path,
    total: u64,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> Result<String, String> {
    let input = File::open(dir.join("mapped.csv")).map_err(|_| FILE)?;
    let mut csv = csv::ReaderBuilder::new()
        .buffer_capacity(128 * 1024)
        .from_reader(Checked::new(input, b','));
    let headers = csv.headers().map_err(|_| FILE)?;
    let column = |key: &str| {
        headers
            .iter()
            .position(|x| x == key)
            .ok_or("Profile column missing in the mapped data.")
    };
    let company = column("company_id")?;
    let keys = r
        .keys
        .iter()
        .map(|k| column(k))
        .collect::<Result<Vec<_>, _>>()?;
    for field in r.references.keys().chain(r.selections.keys()) {
        let idx = column(field)?;
        if idx == company || keys.contains(&idx) {
            return Err("Cannot remap a company or identity field.".into());
        }
    }
    let mut names = vec!["id".to_string()];
    let mut fields = Vec::new();
    for (i, key) in headers.iter().enumerate() {
        if i == company || keys.contains(&i) {
            continue;
        }
        let relation = r.references.get(key).map(|alias| Identity::new(r, alias));
        names.push(if relation.is_some() {
            format!("{key}/id")
        } else {
            key.to_string()
        });
        fields.push((i, r.selections.get(key), relation));
    }
    delivery::validate_columns(StringRecord::from(names.clone()))?;
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let dest = options.open(dir.join("packet.csv")).map_err(|_| FILE)?;
    let mut writer = csv::WriterBuilder::new()
        .buffer_capacity(128 * 1024)
        .from_writer(Sink(dest, Sha256::new()));
    writer.write_record(&names).map_err(|_| FILE)?;
    let mut row = StringRecord::new();
    let mut result = csv::ByteRecord::new();
    let mut id = Vec::with_capacity(80);
    let identity = Identity::new(r, &r.alias);
    let mut n = 0u64;
    while csv.read_record(&mut row).map_err(|_| FILE)? {
        if n.is_multiple_of(512) {
            if cancel.load(Ordering::Relaxed) {
                return Err("Preparation cancelled.".into());
            }
            progress(Stage::Rules, n, total);
        }
        if row[company] != r.source_company {
            return Err("Source company mismatch. No packet was authorized.".into());
        }
        result.clear();
        identity.xid(keys.iter().map(|&i| &row[i]), &mut id)?;
        result.push_field(&id);
        for (idx, selection, relation) in &fields {
            let mut cell = &row[*idx];
            if let Some(map) = selection {
                cell = map
                    .get(cell)
                    .ok_or("Unmapped selection value. Check the profile.")?;
            }
            if let Some(relation) = relation
                && !cell.is_empty()
            {
                relation.xid(std::iter::once(cell), &mut id)?;
                result.push_field(&id);
            } else {
                result.push_field(cell.as_bytes());
            }
        }
        writer.write_byte_record(&result).map_err(|_| FILE)?;
        n += 1;
    }
    if n != total {
        return Err(CHANGED.into());
    }
    let sink = writer.into_inner().map_err(|_| FILE)?;
    progress(Stage::Rules, n, total);
    Ok(format!("{:x}", sink.1.finalize()))
}
