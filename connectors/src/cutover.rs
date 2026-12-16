//! Preflight ownership and workflow rules for a resolved cutover profile.
//! Validation never calls a target. In particular, recognizing an action here
//! does not authorize its execution.
mod business;
pub(crate) mod directory;
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const OPENING: u8 = 1;
const NATIVE: u8 = 2;
const BOTH: u8 = OPENING | NATIVE;
const CONFIG: &str = "Expected a resolved cutover profile with object settings.";
const SNAPSHOT: &str = "Frozen history needs matching snapshot_dates for every company cutoff.";
const DOCUMENTS: &str =
    "Native invoices require three distinct native-only archives for headers, lines and payments.";
const STOCK: &str = "Opening stock needs an opening-only archive entity and ledger valuation.";
const MODES: &str = "Select opening and/or native mode for each entity.";

type Object = Map<String, Value>;

fn object<'a>(value: Option<&'a Value>, empty: &'a Object) -> Result<&'a Object, &'static str> {
    match value {
        None => Ok(empty),
        Some(v) => v.as_object().ok_or(CONFIG),
    }
}

fn modes(entity: &Value) -> Result<u8, &'static str> {
    let Some(list) = entity.get("modes") else {
        return Ok(BOTH);
    };
    let mut mask = 0;
    for mode in list.as_array().ok_or(MODES)? {
        mask |= match mode.as_str() {
            Some("native") => NATIVE,
            Some("opening") => OPENING,
            _ => return Err(MODES),
        };
    }
    (mask != 0).then_some(mask).ok_or(MODES)
}

fn snapshots(config: &Value, cutover: &Object) -> Result<(), &'static str> {
    match cutover.get("frozen_history") {
        None | Some(Value::Bool(false)) => return Ok(()),
        Some(Value::Bool(true)) => {}
        _ => return Err(CONFIG),
    }
    for company in config["companies"].as_array().ok_or(SNAPSHOT)? {
        let source = match &company["source"] {
            Value::Number(n) => n.to_string(),
            Value::String(s) if !s.is_empty() => s.clone(),
            _ => return Err(SNAPSHOT),
        };
        let cutoff = company["cutoff"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(SNAPSHOT)?;
        if config["snapshot_dates"][&source].as_str() != Some(cutoff) {
            return Err(SNAPSHOT);
        }
    }
    Ok(())
}

fn document_archives(entities: &Object, documents: &Object) -> Result<(), &'static str> {
    let mut seen = BTreeSet::new();
    for role in ["headers", "lines", "payments"] {
        let name = documents
            .get(role)
            .and_then(Value::as_str)
            .ok_or(DOCUMENTS)?;
        let spec = entities.get(name).ok_or(DOCUMENTS)?;
        if documents.len() != 3
            || !seen.insert(name)
            || spec["disposition"] != "archive"
            || !matches!(spec["modes"].as_array().map(Vec::as_slice), Some([m]) if m == "native")
        {
            return Err(DOCUMENTS);
        }
    }
    Ok(())
}

fn check_action(model: &str, action: &Value) -> Result<(), &'static str> {
    let err = "Unsupported workflow method or postcondition.";
    let (from, to) = match (model, action["method"].as_str()) {
        ("sale.order", Some("action_confirm")) => ("draft", "sale"),
        ("purchase.order", Some("button_confirm")) => ("draft", "purchase"),
        ("account.move", Some("action_post")) => ("draft", "posted"),
        ("stock.picking", Some("button_validate")) => ("assigned", "done"),
        _ => return Err(err),
    };
    if action["state_field"] != "state" || action["from"] != from || action["to"] != to {
        return Err(err);
    }
    Ok(())
}

/// Check the same ownership rules for a normalized JSON profile as the
/// cutover operator. Never interpolate entity names or source values in errors.
pub fn validate(config: &Value) -> Result<(), String> {
    let empty = Object::new();
    let cfg = config.as_object().ok_or(CONFIG)?;
    let entities = object(cfg.get("entities"), &empty)?;
    let cutover = object(cfg.get("cutover"), &empty)?;
    let roles = object(cutover.get("roles"), &empty)?;
    snapshots(config, cutover)?;
    if roles.keys().any(|alias| !entities.contains_key(alias)) {
        return Err("Cutover roles refer to an unknown entity.".into());
    }
    let documents = object(
        cutover.get("native_documents").filter(|v| !v.is_null()),
        &empty,
    )?;
    if !documents.is_empty() {
        document_archives(entities, documents)?;
    }
    let stock = &config["opening_stock"];
    if !stock.is_null() {
        let spec = stock["entity"]
            .as_str()
            .and_then(|name| entities.get(name))
            .ok_or(STOCK)?;
        if spec["disposition"] != "archive"
            || modes(spec)? != OPENING
            || stock["valuation"] != "ledger"
        {
            return Err(STOCK.into());
        }
    }

    let mut effects = BTreeSet::new();
    for (alias, entity) in entities {
        let spec = entity.as_object().ok_or(CONFIG)?;
        let modes = modes(entity)?;
        let role = roles
            .get(alias)
            .map(|v| v.as_str().ok_or(CONFIG))
            .transpose()?;
        let allowed = match role {
            None | Some("master" | "draft-document" | "evidence") => BOTH,
            Some("opening-ledger" | "opening-stock" | "open-item") => OPENING,
            Some("native-ledger" | "native-stock") => NATIVE,
            _ => return Err("Unknown cutover role.".into()),
        };
        if modes & !allowed != 0 {
            return Err("Cutover role conflicts with the selected modes.".into());
        }
        let action = spec
            .get("native_action")
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(Map::is_empty));
        if entity["disposition"] == "archive" {
            if action.is_some() {
                return Err("An archive cannot invoke a workflow.".into());
            }
            continue;
        }
        if role == Some("evidence") {
            return Err("Evidence must use archive disposition.".into());
        }
        let model = entity["model"].as_str().unwrap_or_default();
        if !documents.is_empty()
            && modes & NATIVE != 0
            && matches!(
                model,
                "account.move" | "account.move.line" | "account.payment"
            )
        {
            return Err("Do not replay a ledger alongside native invoices and payments.".into());
        }
        if model == "stock.quant" {
            return Err("Import counted transfers instead of writing stock projections.".into());
        }
        if matches!(
            model,
            "account.payment" | "account.partial.reconcile" | "stock.valuation.layer"
        ) {
            return Err("Archive this entity or select a tested reconciliation profile.".into());
        }
        if matches!(
            model,
            "sale.order"
                | "purchase.order"
                | "account.move"
                | "account.move.line"
                | "stock.picking"
                | "stock.move"
                | "stock.move.line"
        ) && object(spec.get("fields"), &empty)?.contains_key("state")
        {
            return Err("Workflow state must be reached through a verified action.".into());
        }
        if let Some(action) = action {
            check_action(model, action)?;
            if role.is_none() {
                return Err("Declare a cutover role for each workflow.".into());
            }
            for mode in [OPENING, NATIVE] {
                if modes & mode != 0 && !effects.insert((mode, model)) {
                    return Err("Overlapping workflows own the same model in one mode.".into());
                }
            }
        }
    }
    for mode in [OPENING, NATIVE] {
        if effects.contains(&(mode, "account.move"))
            && effects.contains(&(mode, "stock.picking"))
            && config["cutover"]["valuation"] != "ledger"
        {
            return Err(
                "Mixed ledger and stock posting needs a reconciled valuation bridge.".into(),
            );
        }
    }
    business::validate(config, entities, roles, documents)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frozen_history_is_checked_by_source_company_and_errors_are_redacted() {
        let mut profile = json!({
            "companies":[{"source":3,"cutoff":"2026-01-31"},{"source":"PRIVATE","cutoff":"2026-02-28"}],
            "cutover":{"frozen_history":true},
            "snapshot_dates":{"3":"2026-01-31"}
        });
        assert_eq!(validate(&profile).unwrap_err(), SNAPSHOT);
        profile["snapshot_dates"]["PRIVATE"] = json!("2026-01-31");
        assert_eq!(validate(&profile).unwrap_err(), SNAPSHOT);
        profile["snapshot_dates"]["PRIVATE"] = json!("2026-02-28");
        validate(&profile).unwrap();
    }

    #[test]
    fn three_native_archives_exclude_replay_in_the_same_mode() {
        let archive = json!({"disposition":"archive","modes":["native"]});
        let mut profile = json!({
            "cutover":{"native_documents":{"headers":"h","lines":"l","payments":"p"}},
            "entities":{"h":archive,"l":archive,"p":archive}
        });
        validate(&profile).unwrap();
        for model in ["account.move", "account.move.line", "account.payment"] {
            profile["entities"]["ledger"] = json!({"model":model});
            assert!(validate(&profile).unwrap_err().contains("alongside"));
        }
        profile["entities"]["ledger"] = json!({"model":"account.move","modes":["opening"]});
        validate(&profile).unwrap();
        profile["cutover"]["native_documents"]["payments"] = json!("l");
        assert_eq!(validate(&profile).unwrap_err(), DOCUMENTS);
        profile["cutover"]["native_documents"]["payments"] = json!("p");
        profile["entities"]["p"]["modes"] = json!(["native", "opening"]);
        assert_eq!(validate(&profile).unwrap_err(), DOCUMENTS);
    }

    #[test]
    fn opening_stock_and_evidence_are_archive_only() {
        let mut profile = json!({
            "opening_stock":{"entity":"s","valuation":"ledger"},
            "entities":{"s":{"disposition":"archive","modes":["opening"]}},
            "cutover":{"roles":{"s":"evidence"}}
        });
        validate(&profile).unwrap();
        profile["entities"]["s"]["modes"] = json!(["native"]);
        assert_eq!(validate(&profile).unwrap_err(), STOCK);
        profile["opening_stock"] = Value::Null;
        profile["entities"]["s"]["native_action"] = json!({"method":"action_confirm"});
        assert!(validate(&profile).is_err());
        profile["entities"]["s"] = json!({"model":"res.partner"});
        assert!(validate(&profile).is_err());
    }

    #[test]
    fn workflow_actions_require_a_matching_transition_and_role() {
        for (model, method, from, to) in [
            ("sale.order", "action_confirm", "draft", "sale"),
            ("purchase.order", "button_confirm", "draft", "purchase"),
            ("account.move", "action_post", "draft", "posted"),
            ("stock.picking", "button_validate", "assigned", "done"),
        ] {
            let entity = json!({"model":model,"native_action":{"method":method,"from":from,"to":to,"state_field":"state"}});
            let mut profile = json!({"entities":{"first":entity}});
            assert!(validate(&profile).is_err());
            profile["cutover"] = json!({"roles":{"first":"draft-document"}});
            validate(&profile).unwrap();
            for key in ["method", "from", "to", "state_field"] {
                let mut bad = profile.clone();
                bad["entities"]["first"]["native_action"][key] = json!("PRIVATE");
                assert!(!validate(&bad).unwrap_err().contains("PRIVATE"));
            }
            profile["entities"]["second"] = entity;
            profile["cutover"]["roles"]["second"] = json!("draft-document");
            assert!(validate(&profile).unwrap_err().contains("Overlapping"));
            profile["entities"]["first"]["modes"] = json!(["opening"]);
            profile["entities"]["second"]["modes"] = json!(["native"]);
            validate(&profile).unwrap();
        }
    }

    #[test]
    fn mixed_valuation_requires_ledger_bridge_only_within_one_mode() {
        let mut profile = json!({
            "entities":{
                "m":{"model":"account.move","modes":["native"],"native_action":{"method":"action_post","state_field":"state","from":"draft","to":"posted"}},
                "s":{"model":"stock.picking","modes":["native"],"native_action":{"method":"button_validate","state_field":"state","from":"assigned","to":"done"}}
            },
            "cutover":{"roles":{"m":"native-ledger","s":"native-stock"}}
        });
        assert!(validate(&profile).unwrap_err().contains("valuation"));
        profile["cutover"]["valuation"] = json!("ledger");
        validate(&profile).unwrap();
        profile["cutover"]["valuation"] = Value::Null;
        profile["entities"]["m"]["modes"] = json!(["opening"]);
        assert!(validate(&profile).unwrap_err().contains("conflicts"));
        profile["cutover"]["roles"]["m"] = json!("opening-ledger");
        validate(&profile).unwrap();
    }

    #[test]
    fn owned_projections_state_injection_bad_modes_and_role_typos_are_rejected() {
        for model in [
            "account.partial.reconcile",
            "stock.quant",
            "account.payment",
            "stock.valuation.layer",
        ] {
            assert!(validate(&json!({"entities":{"e":{"model":model}}})).is_err());
        }
        for model in [
            "sale.order",
            "purchase.order",
            "account.move",
            "account.move.line",
            "stock.picking",
            "stock.move",
            "stock.move.line",
        ] {
            let mut profile = json!({"entities":{"e":{"model":model,"fields":{"state":"state"}}}});
            assert!(validate(&profile).is_err());
            profile["entities"]["e"]["disposition"] = json!("archive");
            validate(&profile).unwrap();
        }
        for modes in [json!([]), json!(["other"]), json!("native")] {
            assert_eq!(
                validate(&json!({"entities":{"e":{"modes":modes}}})).unwrap_err(),
                MODES
            );
        }
        let profile = json!({"cutover":{"roles":{"PRIVATE":"master"}}});
        assert!(!validate(&profile).unwrap_err().contains("PRIVATE"));
    }
}
