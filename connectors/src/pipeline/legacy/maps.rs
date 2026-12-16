//! Local mapping and per-source write ledgers. Verify key uniqueness in the
//! source direction. Multiple older keys may intentionally share a master.
use super::{AtomicBool, Connection, SCHEMA, Summary, running, table};

const MAP: &str =
    "Invalid or ambiguous source mapping. Review the original checkpoint and company scope.";
const STAGE: &str = "Invalid checkpoint write stage, target identity or signature.";

pub(super) fn inspect(
    db: &Connection,
    totals: &mut Summary,
    stop: &AtomicBool,
) -> Result<bool, String> {
    let mut known = false;
    let links = table(db, "links")?;
    // Every identifier and expression below is constant. Never interpolate
    // file contents, model names or user-provided mapping keys into SQL.
    for (name, key, model, valid) in [
        ("links", "model,sid", "model", "sid<>0"),
        ("scoped_links", "model,sid,source_company", "model",
            "sid>0 AND typeof(source_company)='integer' AND source_company>0"),
        ("history_links", "source_model,sid,target_model", "source_model",
            "sid>0 AND typeof(target_model)='text' AND trim(target_model)<>''"),
        ("scoped_people", "source,sid,company", "source",
            "sid>0 AND typeof(company)='integer' AND company>0"),
        ("identity", "source_model,sid", "source_model",
            "sid>0 AND typeof(native_model)='text' AND trim(native_model)<>'' AND typeof(signature)='text'
             AND length(signature)=64 AND signature NOT GLOB '*[^a-f0-9]*'"),
    ] {
        running(stop)?;
        if !table(db, name)? {
            continue;
        }
        known = true;
        let sql = format!("SELECT count(*),count(*) FILTER(WHERE sid<0),
            count(*) FILTER(WHERE NOT (typeof({model})='text' AND trim({model})<>''
              AND typeof(sid)='integer' AND typeof(tid)='integer' AND tid>0 AND {valid})),
            EXISTS(SELECT 1 FROM {name} GROUP BY {key} HAVING count(*)>1)
            FROM {name}");
        let (rows, synthetic, bad, duplicate): (u64, u64, u64, bool) = db
            .query_row(&sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|_| SCHEMA)?;
        if bad != 0 || duplicate {
            return Err(MAP.into());
        }
        if name == "scoped_links" && rows != 0 && (!links || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM scoped_links WHERE source_company NOT IN
             (SELECT sid FROM links WHERE model='res.company' AND sid>0))", [], |r| r.get::<_,bool>(0)
        ).map_err(|_| SCHEMA)?) {
            return Err(MAP.into());
        }
        if name == "identity" && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity GROUP BY native_model,tid HAVING count(*)>1)", [], |r| r.get::<_,bool>(0)
        ).map_err(|_| SCHEMA)? {
            return Err(MAP.into());
        }
        totals.mappings += rows;
        totals.synthetic += synthetic;
    }
    if table(db, "audit")? {
        known = true;
        let duplicate: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM audit GROUP BY model,source HAVING count(*)>1)",
                [],
                |r| r.get(0),
            )
            .map_err(|_| SCHEMA)?;
        if duplicate {
            return Err(STAGE.into());
        }
        let mut stmt = db.prepare(
            "SELECT stage,count(*),count(*) FILTER(WHERE
              typeof(model)<>'text' OR trim(model)='' OR typeof(source)<>'text' OR trim(source)=''
              OR (stage<>'held' AND (typeof(company)<>'integer' OR company<=0
                 OR typeof(signature)<>'text' OR length(signature)<>64 OR signature GLOB '*[^a-f0-9]*'))
              OR (stage IN ('verified','created') AND (typeof(target)<>'integer' OR target<=0)))
              FROM audit GROUP BY stage"
        ).map_err(|_| SCHEMA)?;
        let mut cursor = stmt.query([]).map_err(|_| SCHEMA)?;
        while let Some(row) = cursor.next().map_err(|_| SCHEMA)? {
            running(stop)?;
            if row.get::<_, u64>(2).map_err(|_| SCHEMA)? != 0 {
                return Err(STAGE.into());
            }
            let n = row.get::<_, u64>(1).map_err(|_| SCHEMA)?;
            match row.get::<_, String>(0).map_err(|_| STAGE)?.as_str() {
                "verified" => totals.verified += n,
                "pending" | "created" => totals.in_flight += n,
                "held" => totals.held += n,
                "rejected" => totals.unresolved += n,
                _ => return Err(STAGE.into()),
            }
        }
    }
    Ok(known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::legacy::{inspect, inspect_with_cancel};
    use tempfile::tempdir;

    const LINKS: &str = "CREATE TABLE links(model TEXT,sid INTEGER,tid INTEGER);
         CREATE TABLE scoped_links(model TEXT,sid INTEGER,source_company INTEGER,tid INTEGER);
         CREATE TABLE history_links(source_model TEXT,sid INTEGER,target_model TEXT,tid INTEGER);
         INSERT INTO links VALUES('res.company',1,2),('res.company',2,1),('x.stage',-1,6),('x.old',1,2),('x.old',2,2);
         INSERT INTO scoped_links VALUES('x.asset',4,1,16),('x.asset',4,2,2);
         INSERT INTO history_links VALUES('x.old',1,'x.history',11),('x.old',1,'x.document',13);";

    #[test]
    fn distinct_scope_and_merged_keys_are_not_duplicate_identities() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("checkpoint.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(LINKS).unwrap();
        let summary = inspect(&path).unwrap();
        assert_eq!(
            (summary.mappings, summary.synthetic, summary.verified),
            (9, 1, 0)
        );
        assert!(!summary.blocked());
        assert!(summary.message().contains("9 local mappings"));
        assert!(inspect_with_cancel(&path, &AtomicBool::new(true)).is_err());
        for change in [
            "INSERT INTO links VALUES('x.old',1,5)",
            "INSERT INTO links VALUES('x.new',0,1)",
            "INSERT INTO scoped_links VALUES('x.asset',4,1,17)",
            "INSERT INTO scoped_links VALUES('x.asset',1,5,10)",
            "INSERT INTO history_links VALUES('x.old',1,'x.history',12)",
            "UPDATE links SET tid=NULL WHERE model='x.old'",
        ] {
            db.execute_batch("BEGIN").unwrap();
            db.execute_batch(change).unwrap();
            // An inspection always sees a single committed snapshot.
            assert_eq!(inspect(&path).unwrap(), summary);
            assert_eq!(
                super::inspect(&db, &mut Summary::default(), &AtomicBool::new(false)).unwrap_err(),
                MAP
            );
            db.execute_batch("ROLLBACK").unwrap();
        }
    }

    #[test]
    fn empty_or_duplicate_one_to_one_identity_ledger_never_passes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("checkpoint.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE identity(source_model,sid,native_model,tid,signature)")
            .unwrap();
        assert!(inspect(&path).unwrap().blocked());
        db.execute_batch("INSERT INTO identity VALUES('x.old',1,'x.native',7,hex(zeroblob(32)))")
            .unwrap();
        assert_eq!(inspect(&path).unwrap().mappings, 1);
        db.execute_batch("INSERT INTO identity VALUES('x.other',1,'x.native',7,hex(zeroblob(32)))")
            .unwrap();
        assert_eq!(inspect(&path).unwrap_err(), MAP);
    }

    #[test]
    fn audit_keeps_held_and_unconfirmed_receipts_out_of_verified_totals() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("audit.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE audit(model,source,target,stage,signature,company);
             INSERT INTO audit VALUES ('x.order','1',1,'verified',hex(zeroblob(32)),1),
                 ('x.order','2',NULL,'pending',hex(zeroblob(32)),1),
                 ('x.order','3',3,'created',hex(zeroblob(32)),1),
                 ('x.order','4',NULL,'held',NULL,0);",
        )
        .unwrap();
        let s = inspect(&path).unwrap();
        assert_eq!((s.verified, s.in_flight, s.held), (1, 2, 1));
        assert!(s.blocked());
        db.execute_batch("UPDATE audit SET signature='short' WHERE stage='verified'")
            .unwrap();
        assert_eq!(inspect(&path).unwrap_err(), STAGE);
    }
}
