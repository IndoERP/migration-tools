//! Validate the optional original ledger party independently of the billed address.
use super::{Checked, Value, alias, id, json};
use std::collections::HashSet;

const PARTY: &str =
    "Check the billing contact, beneficiary, party aliases and archived financial membership.";

pub(super) struct Party<'a> {
    pub action: &'static str,
    kind: &'static str,
    evidence: &'a Value,
    identities: Value,
    proof: Value,
    financial: HashSet<usize>,
}

pub(super) fn prepare<'a>(data: &'a Value, body: &mut Value) -> Checked<Option<Party<'a>>> {
    let (kind, action, p) = match (data.get("commercial_parent"), data.get("ledger_party")) {
        (None, None) => return Ok(None),
        (Some(v), None) => (
            "commercial_parent",
            "action_post_with_issued_commercial_parent",
            v,
        ),
        (None, Some(v)) => ("ledger_party", "action_post_with_issued_ledger_party", v),
        _ => return Err(PARTY),
    };
    let contact = id(&p["billing_contact_id"])?;
    let target = id(&p["target_id"])?;
    if target == contact {
        return Err(PARTY);
    }
    let bank = p.get("beneficiary_id").ok_or(PARTY)?;
    if !bank.is_null() {
        id(bank)?;
    }
    let key = alias(p["external_id"].as_str().ok_or(PARTY)?)?;
    let items = p["financial_items"]
        .as_object()
        .filter(|m| (1..=5000).contains(&m.len()))
        .ok_or(PARTY)?;
    let mut financial = HashSet::with_capacity(items.len());
    let mut names = Vec::with_capacity(items.len());
    for (name, value) in items {
        names.push(alias(name)?);
        if !financial.insert(id(value)?) {
            return Err(PARTY);
        }
    }
    names.sort_unstable();
    body["financial_line_refs"] = json!(names);
    let mut identities = json!({(key):target});
    let mut proof = json!({"ref":key,"id":target,"items":items});
    if kind == "ledger_party" {
        let billing = alias(p["billing_contact_ref"].as_str().ok_or(PARTY)?)?;
        let hash = p["source_sha256"].as_str().ok_or(PARTY)?;
        if billing == key
            || hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(PARTY);
        }
        identities[billing] = json!(contact);
        proof["billing_ref"] = json!(billing);
        proof["source_sha256"] = json!(hash);
        body["ledger_party_ref"] = json!(key);
        body["billing_contact_ref"] = json!(billing);
        body["source_sha256"] = json!(hash);
    } else {
        body["commercial_parent_ref"] = json!(key);
    }
    Ok(Some(Party {
        kind,
        action,
        evidence: p,
        identities,
        proof,
        financial,
    }))
}

impl Party<'_> {
    pub(super) fn verify(&self, snapshot: &Value, posted: bool) -> Checked<()> {
        let p = self.evidence;
        let doc = &snapshot["document"];
        let bank = doc.get("partner_bank_id").ok_or(PARTY)?;
        if snapshot["bindings"]["res.partner"] != self.identities
            || snapshot["bindings"]["account.move.line"] != p["financial_items"]
            || doc["partner_id"] != p["billing_contact_id"]
            || !(bank == &p["beneficiary_id"] || bank == false && p["beneficiary_id"].is_null())
        {
            return Err(PARTY);
        }
        let target = &p["target_id"];
        let partners = snapshot["partners"]
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or(PARTY)?;
        let direct = self.kind == "commercial_parent";
        if partners[0]["id"] == partners[1]["id"] {
            return Err(PARTY);
        }
        for partner in partners {
            let co = partner.get("company_id").ok_or(PARTY)?;
            if !co.is_null() && co != false && co != &doc["company_id"] {
                return Err(PARTY);
            }
            let billing = partner["id"] == p["billing_contact_id"];
            if !billing && partner["id"] != *target
                || direct
                    && (partner["commercial_partner_id"] != *target
                        || billing && partner["parent_id"] != *target)
            {
                return Err(PARTY);
            }
        }
        let mut count = 0;
        for line in snapshot["lines"].as_array().ok_or(PARTY)? {
            if matches!(
                line["display_type"].as_str(),
                Some("line_note" | "line_section")
            ) {
                continue;
            }
            count += 1;
            if !self.financial.contains(&id(&line["id"])?)
                || line["partner_id"] != *target
                    && (posted || line["partner_id"] != doc["partner_id"])
            {
                return Err(PARTY);
            }
        }
        if count != self.financial.len() {
            return Err(PARTY);
        }
        if posted {
            let source = &doc["issued_installments"]["source"];
            let alternate = if direct {
                "ledger_party"
            } else {
                "commercial_parent"
            };
            if source[self.kind] != self.proof
                || source.get(alternate).is_some()
                || source.get("beneficiary_id") != p.get("beneficiary_id")
                || source["partner_id"] != doc["partner_id"]
            {
                return Err(PARTY);
            }
        }
        Ok(())
    }
}
