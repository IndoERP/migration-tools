//! Deferred directory receipts are stored outside the run digest. Anchor
//! their two endpoints to verified rows in the same namespace and company.
use super::{AtomicBool, Connection, HashMap, SCHEMA, params, running};
use crate::cutover::directory::hierarchy;

const LINK: &str = "Inconsistent employee directory receipts. Check company, parent chains and manager identities.";

pub(super) fn verify_scopes(db: &Connection) -> Result<(), String> {
    let orphan: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM employee_link_receipts l
          WHERE NOT EXISTS (SELECT 1 FROM run_evidence r
          WHERE r.namespace=l.namespace AND r.company=l.company))",
            [],
            |r| r.get(0),
        )
        .map_err(|_| SCHEMA)?;
    if orphan {
        return Err(LINK.into());
    }
    Ok(())
}

pub(super) fn verify(
    db: &Connection,
    ns: &str,
    company: u64,
    stop: &AtomicBool,
) -> Result<(), String> {
    let mut stmt = db.prepare(
        "SELECT l.xid,l.field,l.target,
                CASE WHEN r.xid IS NULL THEN 0
                     WHEN l.target IS NULL THEN 1
                     WHEN l.field='parent_id' THEN t.entity=r.entity
                     WHEN l.field='manager_id' THEN t.entity<>r.entity
                     ELSE 0 END,
                CASE WHEN l.field='manager_id' AND l.target IS NOT NULL THEN r.snapshot END
         FROM employee_link_receipts l
         LEFT JOIN records r ON r.namespace=l.namespace AND r.company=l.company AND r.xid=l.xid AND r.phase='verified'
         LEFT JOIN records t ON t.namespace=l.namespace AND t.company=l.company AND t.xid=l.target AND t.phase='verified'
         WHERE l.namespace=?1 AND l.company=?2"
    ).map_err(|_| SCHEMA)?;
    let mut rows = stmt.query(params![ns, company]).map_err(|_| SCHEMA)?;
    let mut parents = HashMap::new();
    let mut managers = HashMap::new();
    while let Some(row) = rows.next().map_err(|_| LINK)? {
        running(stop)?;
        let owner: String = row.get(0).map_err(|_| LINK)?;
        let field = row
            .get_ref(1)
            .map_err(|_| LINK)?
            .as_str()
            .map_err(|_| LINK)?;
        let target: Option<String> = row.get(2).map_err(|_| LINK)?;
        let links = match field {
            "parent_id" => &mut parents,
            "manager_id" => &mut managers,
            _ => return Err(LINK.into()),
        };
        if !row.get::<_, bool>(3).map_err(|_| LINK)? {
            return Err(LINK.into());
        }
        if let Some(snapshot) = row.get::<_, Option<String>>(4).map_err(|_| LINK)? {
            let data: serde_json::Value = serde_json::from_str(&snapshot).map_err(|_| LINK)?;
            if data["company_id/.id"] == "" {
                return Err(LINK.into());
            }
        }
        if links.insert(owner, target).is_some() {
            return Err(LINK.into());
        }
    }
    if !hierarchy(&parents)
        || managers.iter().any(|(owner, manager)| {
            !parents.contains_key(owner)
                || manager
                    .as_ref()
                    .is_some_and(|id| !parents.contains_key(id) || managers.contains_key(id))
        })
    {
        return Err(LINK.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verify_deferred_links_against_the_original_verified_scope() {
        let db = Connection::open_in_memory().unwrap();
        let stop = AtomicBool::new(false);
        db.execute_batch(
            r#"
            CREATE TABLE run_evidence(namespace,company);
            CREATE TABLE employee_link_receipts(namespace,company,xid,field,target);
            CREATE TABLE records(namespace,company,xid,entity,phase,snapshot);
            INSERT INTO run_evidence VALUES('demo',1);
            INSERT INTO records VALUES
                ('demo',1,'p1','people','verified','{}'),
                ('demo',1,'p2','people','verified','{}'),
                ('demo',1,'d','departments','verified','{"company_id/.id":"1"}');
            INSERT INTO employee_link_receipts VALUES
                ('demo',1,'p1','parent_id',NULL),('demo',1,'p2','parent_id','p1'),
                ('demo',1,'d','parent_id',NULL),('demo',1,'d','manager_id','p2');
        "#,
        )
        .unwrap();
        verify_scopes(&db).unwrap();
        verify(&db, "demo", 1, &stop).unwrap();
        for change in [
            "UPDATE employee_link_receipts SET target='p2' WHERE xid='p1'",
            "UPDATE employee_link_receipts SET target='d' WHERE xid='p2'",
            "UPDATE employee_link_receipts SET field='other' WHERE xid='p1'",
            "UPDATE records SET company=2 WHERE xid='p1'",
            "UPDATE records SET phase='pending' WHERE xid='d'",
            r#"UPDATE records SET snapshot='{"company_id/.id":""}' WHERE xid='d'"#,
            "DELETE FROM records WHERE xid='d'",
            "DELETE FROM employee_link_receipts WHERE xid='p2'",
            "INSERT INTO employee_link_receipts SELECT * FROM employee_link_receipts WHERE xid='p1'",
        ] {
            db.execute_batch("SAVEPOINT trial").unwrap();
            db.execute_batch(change).unwrap();
            assert!(verify(&db, "demo", 1, &stop).is_err(), "{change}");
            db.execute_batch("ROLLBACK TO trial; RELEASE trial")
                .unwrap();
        }
        db.execute_batch("UPDATE employee_link_receipts SET company=2")
            .unwrap();
        assert!(verify_scopes(&db).is_err());
    }
}
