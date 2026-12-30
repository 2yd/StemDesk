//! A compact, offline layer over the same schema used by 'desk schema'.
//! Keep recipes embedded so the binary can travel without the repository.
use std::{fs::OpenOptions, io::Write, path::Path};

use crate::{diagnostic::failure, query};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Group {
    Fx,
    Instruments,
    Nodes,
    Examples,
    Types,
}

const RECIPES: &[(&str, &str, &str)] = &[
    (
        "neuro-bass",
        "FM index LFO, moving comb, saturation. Edit tracks.Bass.modular.nodes.fm.index",
        include_str!("../../../examples/cookbook/neuro-bass.json"),
    ),
    (
        "parallel-distortion",
        "Clean fundamental plus high-passed folded return. Edit buses.Dirt.gain",
        include_str!("../../../examples/cookbook/parallel-distortion.json"),
    ),
    (
        "sidechain",
        "Pulse keys a filtered pad with a reverb send. Edit tracks.Pad.fx.pump.depth",
        include_str!("../../../examples/cookbook/sidechain.json"),
    ),
];
const SOURCES: &[(&str, &str)] = &[
    ("file", "AudioClipSpec"),
    ("stack", "StackSpec"),
    ("sampler", "SamplerSpec"),
    ("modular", "ModularSpec"),
    ("drum_rack", "DrumRackSpec"),
    ("clap", "ClapInstrumentSpec"),
];

pub fn guide() -> Value {
    json!({
        "start":["desk examples neuro-bass -o song.json","desk check song.json","desk render song.json --preview -o take1"],
        "discover":"list fx|nodes|instruments|examples|types → describe NAME [FIELD]. Use node.NAME or instrument.NAME for collisions. schema --type TYPE for full syntax.",
        "edit":"get FILE paths... [--effective [--beat B] | --bars A..B] → edit FILE --if-rev REV --ops JSON [--delete PATH] [--dry-run] → render → report DIR. Undo: undo FILE.",
        "time":"Format 2. Notes [beat,dur,MIDI,vel] or {beat,dur,key,vel,slide?,bend?} from beat 0. Bars from 1, end exclusive. Gains dB. Param: scalar, [[beat,val],...] or LFO.",
        "repeat":"iterate FILE --edit JSON --compare DIR -o NEXT. report NEXT --compare DIR for deltas. batch-ab FILE --variants '[{...},{...}]' -o PAIRS leaves FILE unchanged.",
        "cost":"--preview --focus ID. Limit an excerpt with --bars 1..3. Avoid full schema, show --ir and --full unless needed. explain-cache FILE --changed ID."
    })
}

fn variants<'a>(defs: &'a Value, group: &str) -> &'a [Value] {
    defs[group]["oneOf"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub fn list(group: Group) -> Result<Value> {
    match group {
        Group::Examples => Ok(json!(RECIPES.iter().map(|r| r.0).collect::<Vec<_>>())),
        Group::Instruments => Ok(json!(SOURCES.iter().map(|r| r.0).collect::<Vec<_>>())),
        _ => {
            let schema = query::schema(None)?;
            let defs = &schema["$defs"];
            if matches!(group, Group::Types) {
                return Ok(json!(
                    defs.as_object()
                        .context("Expected schema definitions")?
                        .keys()
                        .collect::<Vec<_>>()
                ));
            }
            let group = if matches!(group, Group::Fx) {
                "FxSpec"
            } else {
                "ModularNodeSpec"
            };
            Ok(Value::Array(
                variants(defs, group)
                    .iter()
                    .map(|s| s["properties"]["type"]["const"].clone())
                    .collect(),
            ))
        }
    }
}

pub fn examples(name: Option<&str>, out: Option<&Path>) -> Result<Value> {
    let Some(name) = name else {
        return Ok(Value::Object(
            RECIPES.iter().map(|r| (r.0.into(), json!(r.1))).collect(),
        ));
    };
    let (_, tip, raw) = RECIPES
        .iter()
        .find(|r| r.0 == name)
        .ok_or_else(|| failure("UNKNOWN_EXAMPLE", json!({"name":name}), "Try desk examples"))?;
    if let Some(path) = out {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(raw.as_bytes())?;
        Ok(json!({"path":path,"tip":tip}))
    } else {
        Ok(serde_json::from_str(raw)?)
    }
}

fn find<'a>(defs: &'a Value, query: &'a str) -> Result<(&'static str, &'a str, &'a Value)> {
    let (prefix, name) = query.split_once('.').unwrap_or(("", query));
    let name = match name {
        "compressor" => "compress",
        "oscillator" => "osc",
        "limiter" => "limit",
        "reverb" => "room",
        other => other,
    };
    for (kind, def) in [("fx", "FxSpec"), ("node", "ModularNodeSpec")] {
        if (prefix.is_empty() || prefix == kind)
            && let Some(item) = variants(defs, def)
                .iter()
                .find(|s| s["properties"]["type"]["const"] == name)
        {
            return Ok((kind, name, item));
        }
    }
    if matches!(prefix, "" | "instrument")
        && let Some((_, ty)) = SOURCES.iter().find(|r| r.0 == name)
    {
        return Ok(("instrument", name, &defs[ty]));
    }
    if prefix.is_empty()
        && let Some(obj) = defs.get(name)
    {
        return Ok(("type", name, obj));
    }
    Err(failure(
        "UNKNOWN_TYPE",
        json!({"name":query}),
        "Try desk list fx, nodes, instruments or types",
    ))
}

// Collapse schema references, options, arrays and enum choices without expanding $defs.
fn shape(v: &Value, defs: &Value) -> String {
    if let Some(r) = v["$ref"].as_str().and_then(|s| s.strip_prefix("#/$defs/")) {
        if defs[r]["enum"].is_array() {
            return shape(&defs[r], defs);
        }
        return r.into();
    }
    if let Some(items) = v["enum"].as_array() {
        return items
            .iter()
            .map(|x| x.as_str().unwrap_or("?"))
            .collect::<Vec<_>>()
            .join("|");
    }
    if let Some(options) = v["anyOf"].as_array() {
        return options
            .iter()
            .filter(|x| x["type"] != "null")
            .map(|x| shape(x, defs))
            .collect::<Vec<_>>()
            .join("|");
    }
    if let Some(items) = v.get("items") {
        let count = v["minItems"]
            .as_u64()
            .filter(|_| v["minItems"] == v["maxItems"])
            .map(|n| format!(";{n}"))
            .unwrap_or_default();
        return format!("[{}{count}]", shape(items, defs));
    }
    if v["additionalProperties"].is_object() {
        return format!("map<{}>", shape(&v["additionalProperties"], defs));
    }
    v["type"]
        .as_str()
        .or_else(|| v["type"][0].as_str())
        .unwrap_or("see schema")
        .into()
}

mod hints;
pub fn describe(query: &str, field: Option<&str>) -> Result<Value> {
    let schema = query::schema(None)?;
    let defs = &schema["$defs"];
    let (kind, name, obj) = find(defs, query)?;
    let Some(props) = obj["properties"].as_object() else {
        ensure!(
            field.is_none(),
            "No direct fields. Use desk schema --type {name}"
        );
        if obj["oneOf"].is_array() {
            return Ok(
                json!({"name":name,"variants":variants(defs,name).iter().map(|s|s["$ref"].as_str().or_else(||s["properties"]["type"]["const"].as_str()).unwrap_or("?")).collect::<Vec<_>>() }),
            );
        }
        let mut res = json!({"name":name,"shape":shape(obj,defs),"description":obj["description"]});
        let tip = hints::tip(kind, name);
        if !tip.is_empty() {
            res["use"] = json!(tip);
        }
        if let Some(example) = hints::example(kind, name) {
            res["example"] = example;
        }
        return Ok(res);
    };
    let mut fields = serde_json::Map::new();
    for (k, v) in props {
        if k == "type" || field.is_some_and(|f| f != k) {
            continue;
        }
        let required = obj["required"]
            .as_array()
            .is_some_and(|a| a.iter().any(|s| s == k));
        let ty = shape(v, defs);
        let mut value = v["default"].clone();
        if kind == "fx" && k == "wet" && value.is_null() {
            value = if matches!(name, "room" | "delay") {
                json!(0.18)
            } else {
                json!(1)
            }
        }
        let bounds = hints::bounds(kind, name, k);
        if field.is_some() {
            let mut detail = json!({"name":name,"field":k,"type":ty,"required":required,"default":value,"automatable":ty.contains("Param")});
            if !bounds.is_empty() {
                detail["limits"] = json!(bounds)
            }
            if ty.contains("Param") {
                detail["automation"] =
                    json!("scalar | [[beat,value],...] | {points:[...]} | {lfo:{...}}")
            }
            return Ok(detail);
        }
        let mut line = ty;
        if required {
            line.push_str(" required");
        } else if !value.is_null() {
            line.push('=');
            line.push_str(&value.to_string());
        }
        if !bounds.is_empty() {
            line.push(' ');
            line.push_str(bounds);
        }
        fields.insert(k.clone(), Value::String(line));
    }
    if let Some(k) = field {
        return Err(failure(
            "UNKNOWN_FIELD",
            json!({"name":name,"field":k}),
            "Omit FIELD to list available parameters",
        ));
    }
    let mut result = json!({"kind":kind,"name":name,"fields":fields});
    if fields
        .values()
        .any(|v| v.as_str().is_some_and(|s| s.contains("Param")))
    {
        result["Param"] = json!("automatable. SignalOrParam also accepts a node ID")
    }
    let tip = hints::tip(kind, name);
    if !tip.is_empty() {
        result["use"] = json!(tip)
    }
    if let Some(example) = hints::example(kind, name) {
        result["example"] = example
    }
    Ok(result)
}
