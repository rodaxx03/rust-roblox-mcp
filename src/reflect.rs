//! Keep headless class data current: `update-reflection` reads the classes,
//! properties and enums of the open Studio through the plugin and adds the
//! ones the bundled database does not know. The result is written to this
//! tool's own folder (never to the shared .rbxreflection location other
//! rbx-dom tools read) and used by this process only.

use rbx_dom_weak::types::VariantType;
use rbx_reflection::{
    ClassDescriptor, DataType, EnumDescriptor, PropertyDescriptor, PropertyKind, PropertySerialization,
    ReflectionDatabase, Scriptability,
};
use serde_json::Value;
use std::path::PathBuf;

pub fn local_db_path() -> PathBuf {
    crate::auth::data_dir().join("reflection.msgpack")
}

/// Point rbx-dom at our database, if `update-reflection` made one. Must run
/// before anything reads the database.
pub fn use_local_db() {
    if std::env::var_os("RBX_DATABASE").is_none() {
        let p = local_db_path();
        if p.is_file() {
            std::env::set_var("RBX_DATABASE", p);
            std::env::set_var("RRMCP_SET_RBX_DATABASE", "1"); // so children do not inherit it
        }
    }
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

fn variant_type(engine: &str) -> Option<VariantType> {
    Some(match engine {
        "bool" => VariantType::Bool,
        "string" | "ProtectedString" => VariantType::String,
        "int" => VariantType::Int32,
        "int64" => VariantType::Int64,
        "float" => VariantType::Float32,
        "double" => VariantType::Float64,
        "Vector3" => VariantType::Vector3,
        "Vector2" => VariantType::Vector2,
        "Vector3int16" | "Vector3Int16" => VariantType::Vector3int16,
        "Vector2int16" | "Vector2Int16" => VariantType::Vector2int16,
        "CFrame" | "CoordinateFrame" => VariantType::CFrame,
        "OptionalCoordinateFrame" => VariantType::OptionalCFrame,
        "Color3" => VariantType::Color3,
        "Color3uint8" => VariantType::Color3uint8,
        "BinaryString" => VariantType::BinaryString,
        "SharedString" => VariantType::SharedString,
        "Region3Int16" => VariantType::Region3int16,
        "Ray" => VariantType::Ray,
        "BrickColor" => VariantType::BrickColor,
        "UDim" => VariantType::UDim,
        "UDim2" => VariantType::UDim2,
        "Rect" | "Rect2D" => VariantType::Rect,
        "NumberRange" => VariantType::NumberRange,
        "NumberSequence" => VariantType::NumberSequence,
        "ColorSequence" => VariantType::ColorSequence,
        "Font" => VariantType::Font,
        "Content" => VariantType::Content,
        "ContentId" => VariantType::ContentId,
        "Faces" => VariantType::Faces,
        "Axes" => VariantType::Axes,
        "PhysicalProperties" => VariantType::PhysicalProperties,
        "Instance" | "Object" | "RefType" => VariantType::Ref,
        _ => return None,
    })
}

pub struct Merge {
    pub classes: usize,
    pub properties: usize,
    pub enums: usize,
    pub enum_items: usize,
    pub studio: String,
}

/// Merge a `reflection_dump` from the plugin into the bundled database and save it.
pub fn merge_and_save(dump: &Value) -> Result<Merge, String> {
    let (db, m) = merge(dump)?;
    let bytes = rmp_serde::to_vec_named(&db).map_err(|e| e.to_string())?;
    // must load back before it replaces anything
    let _check: ReflectionDatabase = rmp_serde::from_slice(&bytes).map_err(|e| format!("bad database: {e}"))?;
    std::fs::create_dir_all(crate::auth::data_dir()).map_err(|e| e.to_string())?;
    std::fs::write(local_db_path(), bytes).map_err(|e| e.to_string())?;
    Ok(m)
}

fn merge(dump: &Value) -> Result<(ReflectionDatabase<'static>, Merge), String> {
    let mut db: ReflectionDatabase<'static> = rbx_reflection_database::get_bundled().clone();
    let mut m = Merge {
        classes: 0,
        properties: 0,
        enums: 0,
        enum_items: 0,
        studio: dump["studio"].as_str().unwrap_or("?").to_string(),
    };
    for e in dump["enums"].as_object().into_iter().flatten() {
        let name = e.0.strip_prefix("Enum.").unwrap_or(e.0);
        let items = e.1.as_object().cloned().unwrap_or_default();
        let entry = db.enums.entry(leak(name)).or_insert_with(|| {
            m.enums += 1;
            EnumDescriptor::new(leak(name))
        });
        for (k, v) in items {
            if !entry.items.contains_key(k.as_str()) {
                entry.items.insert(leak(&k), v.as_u64().unwrap_or(0) as u32);
                m.enum_items += 1;
            }
        }
    }
    let classes = dump["classes"].as_array().ok_or("dump has no classes")?;
    for c in classes {
        let Some(name) = c["n"].as_str() else { continue };
        if !db.classes.contains_key(name) {
            let mut cd = ClassDescriptor::new(leak(name));
            cd.superclass = c["s"].as_str().filter(|s| !s.is_empty()).map(leak);
            db.classes.insert(leak(name), cd);
            m.classes += 1;
        }
    }
    for c in classes {
        let Some(name) = c["n"].as_str() else { continue };
        for p in c["p"].as_array().into_iter().flatten() {
            let Some(pn) = p["n"].as_str() else { continue };
            // known anywhere up the chain? keep the bundled (richer) description
            let known = {
                let mut cur = db.classes.get(name);
                let mut found = false;
                while let Some(cd) = cur {
                    if cd.properties.contains_key(pn) {
                        found = true;
                        break;
                    }
                    cur = cd.superclass.and_then(|s| db.classes.get(s));
                }
                found
            };
            if known {
                continue;
            }
            let data_type = match (p["t"].as_str(), p["e"].as_str()) {
                (Some("Enum"), Some(en)) | (_, Some(en)) if !en.is_empty() => DataType::Enum(leak(en)),
                (Some(t), _) => match variant_type(t) {
                    Some(vt) => DataType::Value(vt),
                    None => continue,
                },
                _ => continue,
            };
            let mut pd = PropertyDescriptor::new(leak(pn), data_type);
            pd.scriptability = Scriptability::ReadWrite;
            pd.kind = PropertyKind::Canonical {
                serialization: if p["s"].as_bool().unwrap_or(false) {
                    PropertySerialization::Serializes
                } else {
                    PropertySerialization::DoesNotSerialize
                },
            };
            if let Some(cd) = db.classes.get_mut(name) {
                cd.properties.insert(leak(pn), pd);
                m.properties += 1;
            }
        }
    }
    Ok((db, m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_classes_properties_and_enums_are_added() {
        let dump = json!({
            "studio": "test",
            "classes": [
                { "n": "Part", "s": "FormFactorPart", "p": [
                    { "n": "Anchored", "t": "bool", "s": true },
                    { "n": "Glow", "t": "float", "s": true },
                    { "n": "Holder", "t": "RefType", "s": true },
                    { "n": "Mood", "t": "Enum", "e": "Material", "s": false } ] },
                { "n": "HoloPanel", "s": "Part", "p": [ { "n": "Frame", "t": "CoordinateFrame", "s": true } ] }
            ],
            "enums": { "Enum.Material": { "Plastic": 256, "Moonstone": 9999 }, "Enum.HoloMode": { "On": 1 } }
        });
        let (db, m) = merge(&dump).unwrap();
        assert_eq!((m.classes, m.properties, m.enums, m.enum_items), (1, 4, 1, 2));
        let part = &db.classes["Part"];
        assert!(matches!(part.properties["Glow"].data_type, DataType::Value(VariantType::Float32)));
        assert!(matches!(part.properties["Holder"].data_type, DataType::Value(VariantType::Ref)));
        assert!(matches!(part.properties["Mood"].data_type, DataType::Enum("Material")));
        assert!(!part.properties.contains_key("Anchored"), "known on BasePart, left alone");
        assert_eq!(db.classes["HoloPanel"].superclass, Some("Part"));
        assert_eq!(db.enums["Material"].items["Moonstone"], 9999);
        let bytes = rmp_serde::to_vec_named(&db).unwrap();
        let back: ReflectionDatabase = rmp_serde::from_slice(&bytes).unwrap();
        assert!(back.classes.contains_key("HoloPanel"));
    }
}
