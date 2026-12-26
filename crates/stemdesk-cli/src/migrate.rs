//! Only emit conversions whose compiled project is unchanged.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::Write, path::Path};
use stemdesk_engine::compile_and_validate;
use tempfile::NamedTempFile;

pub fn run(file: &Path, out: Option<&Path>) -> Result<Value> {
    let original = fs::canonicalize(file)?;
    let base = original.parent().unwrap();
    let (doc, mut before) = compile_and_validate(&original)?;
    ensure!(doc.format_version() == 1, "Expected format 1");
    let mut candidate: Value = serde_json::from_str(&fs::read_to_string(&original)?)?;
    candidate["format"] = json!(2);
    let mut ids = 0;
    let mut conv = 0;
    let mut delays = 0;
    for node in &before.dag.topo_order {
        let channel = match node {
            stemdesk_schema::NodeId::Track(id) => &mut candidate["tracks"][id],
            stemdesk_schema::NodeId::Bus(id) => &mut candidate["buses"][id],
            stemdesk_schema::NodeId::Master => {
                if candidate.get("master").is_none() {
                    continue;
                }
                &mut candidate["master"]
            }
        };
        if let Some(list) = channel.get_mut("fx").and_then(Value::as_array_mut) {
            for (fx, old) in list.iter_mut().zip(before.node_fx(node)) {
                fx["id"] = json!(old.id);
                ids += 1;
                match old.fx_type.as_str() {
                    "room" => {
                        fx["mode"] = json!("conv");
                        conv += 1;
                    }
                    "delay" => {
                        fx["max_delay_ms"] = json!(10000);
                        delays += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    let encoded = serde_json::to_string_pretty(&candidate)? + "\n";
    let parsed = stemdesk_schema::parse_project(&encoded)?;
    let after = stemdesk_schema::compile_project(
        &parsed,
        base,
        Some(&stemdesk_engine::DefaultAssetValidator),
    )?;
    before.source_format = 2;
    ensure!(
        before == after,
        "Conversion changes compiled audio or routing. Keeping format 1"
    );
    if let Some(path) = out {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        ensure!(
            fs::canonicalize(parent)? == base,
            "Write beside the source to preserve relative assets"
        );
        let mut temp = NamedTempFile::new_in(base)?;
        temp.write_all(encoded.as_bytes())?;
        temp.persist_noclobber(path)?;
    }
    Ok(
        json!({"out":out,"equivalent":true,"fx_ids":ids,"room_conv":conv,"delay_10000_ms":delays,"paths":"unchanged"}),
    )
}
