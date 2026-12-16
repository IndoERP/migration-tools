//! Bounded restores with target-owned permanent bindings. Always resolve the
//! aliases at the chosen destination. Never treat a local receipt as a live read.
use super::{BATCH, Reply, Target, XML_IDS, parameters, positive};
use crate::Request;
use crate::report::{original_allocations as partial, private_counterparties as party};
use serde_json::{Value, json};
use std::collections::HashSet;

const MODEL: &str = "account.partial.reconcile";
const PARTNER: &str = "res.partner";

impl Target<'_> {
    pub(super) fn open_allocations(&self, req: &Request) -> Reply {
        let restore = req.operation == "restore-open-allocations";
        let data = &req.body;
        let plan = partial::plan(data)?;
        if plan.company as u64 != self.company
            || restore != plan.receipt_sha256.is_none()
            || restore && !self.allow_write
        {
            return Err(
                "Use an approved fresh restore plan or a complete receipt for verification.".into(),
            );
        }
        let endpoints = &data["endpoints"];
        let aliases: Vec<Value> = endpoints
            .as_object()
            .ok_or(XML_IDS)?
            .keys()
            .cloned()
            .map(Value::String)
            .collect();
        if self.ids("account.move.line", &aliases)? != *endpoints {
            return Err(XML_IDS.into());
        }
        let mut seen = HashSet::new();
        let mut result = json!({});
        let size = partial::batch(data)?;
        let fields = partial::FIELDS.map(String::from);
        for (index, rows) in plan.body["allocations"]
            .as_array()
            .ok_or(BATCH)?
            .chunks(size)
            .enumerate()
        {
            let reply;
            let ids = if restore {
                let body = json!({"allocations":rows});
                let key = format!("{}-{index}", plan.plan_sha256);
                reply = self.call(MODEL, plan.action, parameters(&body)?, Some(&key), false)?;
                reply.as_array().ok_or(BATCH)?.as_slice()
            } else {
                let start = index * size;
                data["after"]["ids"]
                    .as_array()
                    .ok_or(BATCH)?
                    .get(start..start + rows.len())
                    .ok_or(BATCH)?
            };
            if ids.len() != rows.len() || ids.iter().any(|i| positive(i).is_none()) {
                return Err(BATCH.into());
            }
            let records = self.records(MODEL, ids, &fields)?;
            partial::verify_rows(plan.company, rows, endpoints, ids, &records, &mut seen)?;
            for (row, id) in rows.iter().zip(ids) {
                result[row["reference"].as_str().ok_or(XML_IDS)?] = id.clone();
            }
        }
        Ok(result)
    }

    pub(super) fn archived_party(&self, req: &Request) -> Reply {
        let restore = req.operation == "restore-private-counterparty";
        let alias = req.body["external_id"].as_str().ok_or(XML_IDS)?;
        if req.body.as_object().is_none_or(|m| m.len() != 1) || restore && !self.allow_write {
            return Err("Supply only an opaque external ID and authorize any restore.".into());
        }
        party::validate(self.company, alias)?;
        let meta = self.read(PARTNER, "fields_get", &json!({"attributes":["selection"]}))?;
        let load = party::prepare(self.company, alias, &meta)?;
        let names = [Value::from(alias)];
        let mut bindings = self.ids(PARTNER, &names)?;
        let mut created = None;
        if bindings.get(alias).is_none() && restore {
            let result = self.execute(&Request {
                operation: "load".into(),
                entity: PARTNER.into(),
                fields: load.fields,
                body: load.body,
                key: Value::String(load.key),
                ..Default::default()
            })?;
            let [id] = result[0].as_array().ok_or(BATCH)?.as_slice() else {
                return Err(BATCH.into());
            };
            created = Some(positive(id).ok_or(BATCH)?);
            bindings = self.ids(PARTNER, &names)?;
            if bindings[alias] != *id {
                return Err(XML_IDS.into());
            }
        }
        let records = if let Some(id) = bindings.get(alias) {
            self.records(PARTNER, std::slice::from_ref(id), &party::fields())?
        } else {
            json!({})
        };
        Ok(json!(party::readback(
            self.company,
            alias,
            &bindings,
            &records,
            created
        )?))
    }
}
