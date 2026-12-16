use super::*;
use serde_json::json;

fn project() -> (TempDir, PathBuf, Recipe) {
    let dir = tempfile::tempdir().unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/delivery");
    for f in [
        "contacts.json",
        "contacts.csv",
        "contacts.studio.json",
        "profile.json",
    ] {
        fs::copy(examples.join(f), dir.path().join(f)).unwrap();
    }
    let file = dir.path().join("contacts.studio.json");
    let mut recipe = Recipe::load(&dir.path().join("profile.json"), &file, 0).unwrap();
    recipe.checkpoint_dir = dir.path().join("packet");
    (dir, file, recipe)
}
fn preview(r: &Recipe, file: &Path) -> Result<Prepared, String> {
    r.prepare(file, 0, &AtomicBool::new(false), &mut |_, _, _| {})
}
#[test]
fn stable_external_ids_and_real_progress() {
    let (dir, file, r) = project();
    let mut steps = vec![];
    let p = r
        .prepare(&file, 0, &AtomicBool::new(false), &mut |s, n, t| {
            steps.push((s, n, t))
        })
        .unwrap();
    assert_eq!(steps.last(), Some(&(Stage::Rules, 2, 2)));
    let bytes = fs::read_to_string(p.dir.path().join("packet.csv")).unwrap();
    assert!(bytes.starts_with("id,name,active\n__import__.mig_0c0c6b073d5dad9e9a5044d15c998545f429695549493a306eb364bc5a42ccc5,Contoh A,true\n"));
    assert_eq!(p.fingerprint, format!("{:x}", Sha256::digest(&bytes)));
    assert!(!dir.path().join("review.csv").exists());
    let scratch = p.dir.path().to_owned();
    drop(p);
    assert!(!scratch.exists());
}

#[test]
fn field_selection_and_reference_are_resolved_once_per_mapping() {
    let (d, file, mut r) = project();
    let path = d.path().join("contacts.json");
    let mut job: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    job["nodes"][2]["mapping"]["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source":"region","target":"region_id"}));
    fs::write(&path, job.to_string()).unwrap();
    fs::write(
        d.path().join("contacts.csv"),
        "id,company_id,display_name,active,region\nC1,10,Contoh A,yes,North\n",
    )
    .unwrap();
    r.references.insert("region_id".into(), "regions".into());
    r.selections.insert("region_id".into(), BTreeMap::new());
    assert!(preview(&r, &file).is_err());
    r.selections
        .get_mut("region_id")
        .unwrap()
        .insert("North".into(), "2".into());
    let p = preview(&r, &file).unwrap();
    let str = fs::read_to_string(p.dir.path().join("packet.csv")).unwrap();
    assert!(str.starts_with("id,name,active,region_id/id\n"));
    assert!(str.ends_with(
        ",__import__.mig_c26e3e21f68121f501f3e2c787f175ada29ad5fbd8fddc9bdbcb7cbfdf5e7fa1\n"
    ));
}

#[test]
fn stale_preview_cross_company_and_archive_are_stops() {
    let (dir, file, r) = project();
    let p = preview(&r, &file).unwrap();
    let input = dir.path().join("contacts.csv");
    fs::write(
        &input,
        "id,company_id,display_name,active\nC1,10,Changed,true\n",
    )
    .unwrap();
    assert_eq!(
        r.execute(
            &file,
            0,
            &p,
            Mode::Qa,
            &AtomicBool::new(false),
            &mut |_, _, _| {}
        )
        .unwrap_err(),
        CHANGED
    );
    assert!(!r.checkpoint_dir.exists());
    fs::write(
        &input,
        "id,company_id,display_name,active\nC1,20,Changed,true\n",
    )
    .unwrap();
    assert!(preview(&r, &file).is_err());
    fs::write(dir.path().join("provenance.json"), "{}").unwrap();
    assert!(review_only(&file));
    assert!(job(&file, 0, &r).is_err());
}
#[test]
fn block_duplicate_keys_in_config_missing_scope_and_unsupported_models() {
    let (_d, file, mut r) = project();
    r.keys.push(r.keys[0].clone());
    assert!(preview(&r, &file).is_err());
    r.keys.pop();
    r.source = Some(Request::default());
    assert!(r.check().is_err());
    r.source = None;
    for model in [
        "account.move",
        "stock.quant",
        "approval.request",
        "ir.model.data",
        "res.users",
    ] {
        r.delivery.model = model.into();
        assert!(r.check().is_err());
    }
}
