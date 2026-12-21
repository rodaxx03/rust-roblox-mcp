//! Headless mode: edit .rbxl / .rbxlx place files directly, without Studio.
//!
//! The same ops as the Studio plugin (tree, find, get, set, create, delete,
//! clone, script_*, grep, undo, batch) run in-process on a `WeakDom`, with the
//! same JSON in and out. Every change is a transaction: the place is
//! snapshotted first and restored if the op fails, and the snapshots are the
//! undo history. Nothing touches the disk until `place save`.

use rbx_dom_weak::types::{
    Axes, CustomPhysicalProperties, Faces, PhysicalProperties,
    BrickColor, CFrame, Color3, Color3uint8, ColorSequence, ColorSequenceKeypoint, Content,
    ContentId, Enum, Font, FontStyle, FontWeight, Matrix3, NumberRange, NumberSequence,
    NumberSequenceKeypoint, Rect, Ref, Tags, UDim, UDim2, Variant, VariantType, Vector2,
    Vector2int16, Vector3, Vector3int16,
};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rbx_reflection::{
    ClassDescriptor, DataType, PropertyDescriptor, PropertyKind, PropertySerialization, ReflectionDatabase, Scriptability,
};
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

type R<T> = Result<T, String>;

const MAX_UNDO: usize = 30;
/// Undo snapshots are whole places: cap their total size too.
const MAX_UNDO_BYTES: usize = 256 * 1024 * 1024;

fn db() -> &'static ReflectionDatabase<'static> {
    rbx_reflection_database::get().unwrap_or_else(|_| rbx_reflection_database::get_bundled())
}

// ---------------------------------------------------------------------------
// Document
// ---------------------------------------------------------------------------

pub struct Doc {
    dom: WeakDom,
    pub path: PathBuf,
    binary: bool,
    pub dirty: bool,
    undo: Vec<Vec<u8>>,
    redo: Vec<Vec<u8>>,
    /// size and mtime of the file when it was opened or last saved
    stamp: Option<(u64, std::time::SystemTime)>,
    /// parent -> name -> children with that name, rebuilt after structural changes
    index: std::cell::RefCell<std::collections::HashMap<Ref, std::collections::HashMap<String, Vec<Ref>>>>,
}

fn file_stamp(p: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Studio writes <place>.lock next to a local place it has open.
pub fn studio_lock(p: &Path) -> bool {
    let mut l = p.as_os_str().to_owned();
    l.push(".lock");
    Path::new(&l).exists()
}

fn is_binary_path(p: &Path) -> R<bool> {
    match p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("rbxl") | Some("rbxm") => Ok(true),
        Some("rbxlx") | Some("rbxmx") => Ok(false),
        _ => Err(format!("{}: use .rbxl, .rbxlx, .rbxm or .rbxmx", p.display())),
    }
}

fn snapshot(dom: &WeakDom) -> R<Vec<u8>> {
    let mut buf = Vec::new();
    rbx_binary::to_writer(&mut buf, dom, dom.root().children()).map_err(|e| e.to_string())?;
    Ok(buf)
}

fn restore(bytes: &[u8]) -> R<WeakDom> {
    rbx_binary::from_reader(bytes).map_err(|e| e.to_string())
}

impl Doc {
    fn with(dom: WeakDom, path: &Path, binary: bool, dirty: bool) -> Doc {
        Doc {
            dom,
            path: path.to_path_buf(),
            binary,
            dirty,
            undo: vec![],
            redo: vec![],
            stamp: file_stamp(path),
            index: Default::default(),
        }
    }

    /// Forget the name index after anything that adds, removes, moves or renames instances.
    fn touch(&self) {
        self.index.borrow_mut().clear();
    }

    fn set_dom(&mut self, dom: WeakDom) {
        self.dom = dom;
        self.touch();
    }

    pub fn open(path: &Path) -> R<Doc> {
        let binary = is_binary_path(path)?;
        let f = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let r = BufReader::new(f);
        let dom = if binary {
            rbx_binary::from_reader(r).map_err(|e| format!("{}: {e}", path.display()))?
        } else {
            rbx_xml::from_reader_default(r).map_err(|e| format!("{}: {e}", path.display()))?
        };
        Ok(Doc::with(dom, path, binary, false))
    }

    /// A new place with the usual services, a baseplate and a spawn.
    pub fn new_place(path: &Path) -> R<Doc> {
        let binary = is_binary_path(path)?;
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let base = InstanceBuilder::new("Part")
            .with_name("Baseplate")
            .with_property("Anchored", true)
            .with_property("Locked", true)
            .with_property("Size", Vector3::new(512.0, 16.0, 512.0))
            .with_property("CFrame", CFrame::new(Vector3::new(0.0, -8.0, 0.0), Matrix3::identity()))
            .with_property("Color", Color3::new(0.357, 0.365, 0.412));
        let spawn = InstanceBuilder::new("SpawnLocation")
            .with_name("SpawnLocation")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(12.0, 1.0, 12.0))
            .with_property("CFrame", CFrame::new(Vector3::new(0.0, 0.5, 0.0), Matrix3::identity()));
        dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace").with_child(base).with_child(spawn));
        for svc in [
            "Players", "Lighting", "ReplicatedFirst", "ReplicatedStorage", "ServerScriptService",
            "ServerStorage", "StarterGui", "StarterPack", "SoundService", "Teams", "Chat",
        ] {
            dom.insert(root, InstanceBuilder::new(svc).with_name(svc));
        }
        dom.insert(
            root,
            InstanceBuilder::new("StarterPlayer")
                .with_name("StarterPlayer")
                .with_child(InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"))
                .with_child(InstanceBuilder::new("StarterCharacterScripts").with_name("StarterCharacterScripts")),
        );
        Ok(Doc::with(dom, path, binary, true))
    }

    pub fn save(&mut self, to: Option<&Path>, force: bool) -> R<PathBuf> {
        let path = to.map(Path::to_path_buf).unwrap_or_else(|| self.path.clone());
        let binary = is_binary_path(&path)?;
        if !force {
            if studio_lock(&path) {
                return Err(format!(
                    "{} is open in Studio (a .lock file is next to it); saving would fight Studio's copy. Close it there, save elsewhere, or pass force",
                    path.display()
                ));
            }
            if path == self.path && self.stamp.is_some() && file_stamp(&path) != self.stamp {
                return Err(format!(
                    "{} changed on disk since it was opened here; reopen it, save elsewhere, or pass force",
                    path.display()
                ));
            }
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        // Write to a temp file, then rename: a failed save never damages the file.
        let tmp = path.with_extension(format!(
            "{}.tmp",
            path.extension().and_then(|e| e.to_str()).unwrap_or("rbxl")
        ));
        {
            let f = fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
            let w = BufWriter::new(f);
            let refs = self.dom.root().children().to_vec();
            let r = if binary {
                rbx_binary::to_writer(w, &self.dom, &refs).map_err(|e| e.to_string())
            } else {
                rbx_xml::to_writer_default(w, &self.dom, &refs).map_err(|e| e.to_string())
            };
            if let Err(e) = r {
                let _ = fs::remove_file(&tmp);
                return Err(format!("save failed: {e}"));
            }
        }
        fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
        if path == self.path || to.is_some() {
            self.stamp = file_stamp(&path);
        }
        if to.is_none() || path == self.path {
            self.dirty = false;
        }
        if to.is_some() {
            self.path = path.clone();
            self.binary = binary;
            self.dirty = false;
        }
        Ok(path)
    }

    pub fn summary(&self) -> Value {
        json!({
            "session": "file", "dm": "File",
            "place": self.path.file_name().map(|n| n.to_string_lossy().into_owned()),
            "path": self.path.to_string_lossy(),
            "format": if self.binary { "binary" } else { "xml" },
            "dirty": self.dirty,
            "instances": self.dom.descendants().count().saturating_sub(1),
            "undo": self.undo.len(), "redo": self.redo.len(),
        })
    }

    fn push_undo(&mut self, snap: Vec<u8>) {
        self.undo.push(snap);
        while self.undo.len() > MAX_UNDO
            || (self.undo.len() > 1 && self.undo.iter().map(Vec::len).sum::<usize>() > MAX_UNDO_BYTES)
        {
            self.undo.remove(0);
        }
    }

    /// Run `f` as one undo step; restore the place if it fails.
    fn txn<T>(&mut self, f: impl FnOnce(&mut Doc) -> R<T>) -> R<T> {
        let snap = snapshot(&self.dom)?;
        match f(self) {
            Ok(v) => {
                self.push_undo(snap);
                self.redo.clear();
                self.dirty = true;
                Ok(v)
            }
            Err(e) => {
                self.set_dom(restore(&snap)?);
                Err(e)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

fn esc(name: &str) -> String {
    name.replace('.', "\\.")
}

fn split_path(p: &str) -> Vec<String> {
    let chars: Vec<char> = p.chars().collect();
    let (mut segs, mut buf, mut i) = (Vec::new(), String::new(), 0);
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() {
            buf.push(chars[i + 1]);
            i += 2;
        } else if c == '.' {
            if !buf.is_empty() {
                segs.push(std::mem::take(&mut buf));
            }
            i += 1;
        } else if c == '[' && i + 1 < chars.len() && (chars[i + 1] == '"' || chars[i + 1] == '\'') {
            let q = chars[i + 1];
            let rest: String = chars[i + 2..].iter().collect();
            if let Some(end) = rest.find(&format!("{q}]")) {
                if !buf.is_empty() {
                    segs.push(std::mem::take(&mut buf));
                }
                segs.push(rest[..end].to_string());
                i += 2 + rest[..end].chars().count() + 2;
            } else {
                buf.push(c);
                i += 1;
            }
        } else {
            buf.push(c);
            i += 1;
        }
    }
    if !buf.is_empty() {
        segs.push(buf);
    }
    segs
}

impl Doc {
    fn path_of(&self, r: Ref) -> String {
        let root = self.dom.root_ref();
        if r == root {
            return "game".into();
        }
        let mut parts = vec![];
        let mut cur = r;
        while cur != root && cur.is_some() {
            let Some(i) = self.dom.get_by_ref(cur) else { break };
            let mut seg = esc(&i.name);
            // a later sibling with the same name gets #k, so every path is unique
            if let Some(p) = self.dom.get_by_ref(i.parent()) {
                let same: Vec<Ref> = p.children().iter().copied().filter(|c| self.dom.get_by_ref(*c).is_some_and(|x| x.name == i.name)).collect();
                if same.len() > 1 && same[0] != cur {
                    let k = same.iter().position(|c| *c == cur).unwrap_or(0) + 1;
                    seg.push_str(&format!("#{k}"));
                }
            }
            parts.push(seg);
            cur = i.parent();
        }
        parts.reverse();
        parts.join(".")
    }

    fn named(&self, parent: Ref, name: &str) -> Vec<Ref> {
        let mut idx = self.index.borrow_mut();
        let map = idx.entry(parent).or_insert_with(|| {
            let mut m: std::collections::HashMap<String, Vec<Ref>> = std::collections::HashMap::new();
            if let Some(p) = self.dom.get_by_ref(parent) {
                for c in p.children() {
                    if let Some(i) = self.dom.get_by_ref(*c) {
                        m.entry(i.name.clone()).or_default().push(*c);
                    }
                }
            }
            m
        });
        map.get(name).cloned().unwrap_or_default()
    }

    fn child_named(&self, parent: Ref, name: &str) -> R<Option<Ref>> {
        if let Some(r) = self.named(parent, name).first() {
            return Ok(Some(*r));
        }
        let p = match self.dom.get_by_ref(parent) {
            Some(p) => p,
            None => return Ok(None),
        };
        let kids = p.children();
        // services may be addressed by class name too (game.Workspace)
        if parent == self.dom.root_ref() {
            if let Some(c) = kids.iter().copied().find(|c| self.dom.get_by_ref(*c).is_some_and(|i| i.class == name)) {
                return Ok(Some(c));
            }
        }
        // Name#k: the k-th child called Name
        if let Some((base, k)) = name.rsplit_once('#') {
            if let Ok(k) = k.parse::<usize>() {
                if let Some(r) = self.named(parent, base).get(k.wrapping_sub(1)) {
                    return Ok(Some(*r));
                }
            }
        }
        // case-insensitive, only when unambiguous
        let l = name.to_lowercase();
        let m: Vec<Ref> = kids.iter().copied().filter(|c| self.dom.get_by_ref(*c).is_some_and(|i| i.name.to_lowercase() == l)).collect();
        match m.len() {
            0 => Ok(None),
            1 => Ok(Some(m[0])),
            n => Err(format!("'{name}' matches {n} children of {} by case only; write the exact name", self.path_of(parent))),
        }
    }

    fn resolve(&self, p: &str) -> R<Ref> {
        let root = self.dom.root_ref();
        if p.is_empty() || p == "game" {
            return Ok(root);
        }
        let segs = split_path(p);
        let start = usize::from(segs.first().is_some_and(|s| s.eq_ignore_ascii_case("game")));
        let mut cur = root;
        for s in &segs[start..] {
            cur = self
                .child_named(cur, s)?
                .ok_or_else(|| format!("'{s}' not found under {}", self.path_of(cur)))?;
        }
        Ok(cur)
    }

    fn need_list(&self, a: &Value) -> R<Vec<Ref>> {
        let mut out = vec![];
        if let Some(p) = a.get("path").and_then(Value::as_str) {
            out.push(self.resolve(p)?);
        }
        for p in a.get("paths").and_then(Value::as_array).into_iter().flatten() {
            out.push(self.resolve(p.as_str().unwrap_or(""))?);
        }
        if out.is_empty() {
            return Err("give path or paths".into());
        }
        Ok(out)
    }

    fn class_of(&self, r: Ref) -> &str {
        self.dom.get_by_ref(r).map(|i| i.class.as_str()).unwrap_or("")
    }

    fn descendants(&self, root: Ref) -> Vec<Ref> {
        self.dom.descendants_of(root).map(|i| i.referent()).filter(|r| *r != root).collect()
    }
}

fn is_a(class: &str, base: &str) -> bool {
    if class == base || base == "Instance" {
        return true;
    }
    let d = db();
    match d.classes.get(class) {
        Some(c) => d.superclasses_iter(c).any(|s| s.name == base),
        None => false,
    }
}

fn is_script(class: &str) -> bool {
    is_a(class, "LuaSourceContainer")
}

// ---------------------------------------------------------------------------
// Reflection helpers
// ---------------------------------------------------------------------------

/// The canonical descriptor for `name` on `class` (aliases followed,
/// case-insensitive fallback).
fn prop_desc(class: &str, name: &str) -> Option<&'static PropertyDescriptor<'static>> {
    let d = db();
    let c = d.classes.get(class)?;
    let mut found = None;
    for cls in d.superclasses_iter(c) {
        if let Some(p) = cls.properties.get(name) {
            found = Some((cls, p));
            break;
        }
    }
    if found.is_none() {
        let l = name.to_lowercase();
        'outer: for cls in d.superclasses_iter(c) {
            for (k, p) in &cls.properties {
                if k.to_lowercase() == l {
                    found = Some((cls, p));
                    break 'outer;
                }
            }
        }
    }
    let (cls, p) = found?;
    if let PropertyKind::Alias { alias_for } = &p.kind {
        return d.superclasses_iter(cls).find_map(|c2| c2.properties.get(alias_for));
    }
    Some(p)
}

fn class_desc(class: &str) -> Option<&'static ClassDescriptor<'static>> {
    db().classes.get(class)
}

fn enum_name_for(class: &str, prop: &str) -> Option<&'static str> {
    match prop_desc(class, prop).map(|p| &p.data_type) {
        Some(DataType::Enum(n)) => Some(n),
        _ => None,
    }
}

fn enum_item_name(enum_name: &str, value: u32) -> Option<String> {
    db().enums
        .get(enum_name)?
        .items
        .iter()
        .find(|(_, v)| **v == value)
        .map(|(k, _)| k.to_string())
}

// ---------------------------------------------------------------------------
// Values: Variant <-> JSON (same formats as the plugin)
// ---------------------------------------------------------------------------

fn rn(x: f64) -> Value {
    if !x.is_finite() {
        return json!(x.to_string());
    }
    let r = (x * 1e6).round() / 1e6;
    if r == r.trunc() && r.abs() < 1e15 {
        json!(r as i64)
    } else {
        json!(r)
    }
}

fn hex(c: &Color3) -> Value {
    let exact = |x: f32| ((x * 255.0) - (x * 255.0).round()).abs() < 1e-3;
    // hex only when exact; otherwise floats, so read-then-write keeps the value
    if c.r > 1.0 || c.g > 1.0 || c.b > 1.0 || !(exact(c.r) && exact(c.g) && exact(c.b)) {
        return json!([rn(c.r as f64), rn(c.g as f64), rn(c.b as f64)]);
    }
    let b = |x: f32| ((x * 255.0).round().clamp(0.0, 255.0)) as u8;
    json!(format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b)))
}

fn v3(v: &Vector3) -> Value {
    json!([rn(v.x as f64), rn(v.y as f64), rn(v.z as f64)])
}

// Rotation matrices: rows of the CFrame, Roblox's YXZ orientation order.
type M3 = [[f64; 3]; 3];

fn m3_of(m: &Matrix3) -> M3 {
    let r = |v: &Vector3| [v.x as f64, v.y as f64, v.z as f64];
    [r(&m.x), r(&m.y), r(&m.z)]
}

fn matrix3_of(m: &M3) -> Matrix3 {
    let v = |r: &[f64; 3]| Vector3::new(r[0] as f32, r[1] as f32, r[2] as f32);
    Matrix3::new(v(&m[0]), v(&m[1]), v(&m[2]))
}

fn mul(a: &M3, b: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}

fn transpose(a: &M3) -> M3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            o[i][j] = a[j][i];
        }
    }
    o
}

fn apply(a: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

fn from_orientation(deg: [f64; 3]) -> M3 {
    let [x, y, z] = deg.map(f64::to_radians);
    let (sx, cx, sy, cy, sz, cz) = (x.sin(), x.cos(), y.sin(), y.cos(), z.sin(), z.cos());
    let rx = [[1.0, 0.0, 0.0], [0.0, cx, -sx], [0.0, sx, cx]];
    let ry = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
    let rz = [[cz, -sz, 0.0], [sz, cz, 0.0], [0.0, 0.0, 1.0]];
    mul(&mul(&ry, &rx), &rz)
}

fn to_orientation(m: &M3) -> [f64; 3] {
    let x = (-m[1][2]).clamp(-1.0, 1.0).asin();
    let y = m[0][2].atan2(m[2][2]);
    let z = m[1][0].atan2(m[1][1]);
    [x.to_degrees(), y.to_degrees(), z.to_degrees()]
}

fn look_at(pos: [f64; 3], target: [f64; 3]) -> M3 {
    let f = [target[0] - pos[0], target[1] - pos[1], target[2] - pos[2]];
    let len = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt().max(1e-9);
    let back = [-f[0] / len, -f[1] / len, -f[2] / len]; // Z axis points backwards
    let up0 = if back[1].abs() > 0.999 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let right = cross(up0, back);
    let rl = (right[0] * right[0] + right[1] * right[1] + right[2] * right[2]).sqrt().max(1e-9);
    let right = right.map(|v| v / rl);
    let up = cross(back, right);
    // columns are right, up, back
    [[right[0], up[0], back[0]], [right[1], up[1], back[1]], [right[2], up[2], back[2]]]
}

fn cf_mul(a: &CFrame, b: &CFrame) -> CFrame {
    let ra = m3_of(&a.orientation);
    let p = apply(&ra, [b.position.x as f64, b.position.y as f64, b.position.z as f64]);
    let rot = mul(&ra, &m3_of(&b.orientation));
    CFrame::new(
        Vector3::new(a.position.x + p[0] as f32, a.position.y + p[1] as f32, a.position.z + p[2] as f32),
        matrix3_of(&rot),
    )
}

fn cf_json(c: &CFrame) -> Value {
    let o = to_orientation(&m3_of(&c.orientation));
    json!({ "pos": v3(&c.position), "rot": [rn(o[0]), rn(o[1]), rn(o[2])] })
}

impl Doc {
    fn enc(&self, v: &Variant, enum_name: Option<&str>) -> Value {
        match v {
            Variant::Bool(b) => json!(b),
            Variant::String(s) => json!(s),
            Variant::Int32(n) => json!(n),
            Variant::Int64(n) => json!(n),
            Variant::Float32(f) => rn(*f as f64),
            Variant::Float64(f) => rn(*f),
            Variant::Vector3(v) => v3(v),
            Variant::Vector2(v) => json!([rn(v.x as f64), rn(v.y as f64)]),
            Variant::Vector3int16(v) => json!([v.x, v.y, v.z]),
            Variant::Vector2int16(v) => json!([v.x, v.y]),
            Variant::Color3(c) => hex(c),
            Variant::Color3uint8(c) => json!(format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)),
            Variant::CFrame(c) => cf_json(c),
            Variant::OptionalCFrame(Some(c)) => cf_json(c),
            Variant::OptionalCFrame(None) => Value::Null,
            Variant::UDim(u) => json!([rn(u.scale as f64), u.offset]),
            Variant::UDim2(u) => json!([rn(u.x.scale as f64), u.x.offset, rn(u.y.scale as f64), u.y.offset]),
            Variant::Enum(e) => enum_name
                .and_then(|n| enum_item_name(n, e.to_u32()))
                .map(Value::String)
                .unwrap_or_else(|| json!(e.to_u32())),
            Variant::EnumItem(e) => enum_item_name(&e.ty, e.value).map(Value::String).unwrap_or_else(|| json!(e.value)),
            Variant::BrickColor(b) => json!(b.to_string()),
            Variant::Ref(r) => {
                if r.is_some() && self.dom.get_by_ref(*r).is_some() {
                    json!(self.path_of(*r))
                } else {
                    Value::Null
                }
            }
            Variant::NumberRange(n) => json!([rn(n.min as f64), rn(n.max as f64)]),
            Variant::Rect(r) => json!([rn(r.min.x as f64), rn(r.min.y as f64), rn(r.max.x as f64), rn(r.max.y as f64)]),
            Variant::NumberSequence(s) => {
                Value::Array(s.keypoints.iter().map(|k| json!([rn(k.time as f64), rn(k.value as f64)])).collect())
            }
            Variant::ColorSequence(s) => {
                Value::Array(s.keypoints.iter().map(|k| json!([rn(k.time as f64), hex(&k.color)])).collect())
            }
            Variant::Font(f) => json!({ "family": f.family, "weight": format!("{:?}", f.weight), "style": format!("{:?}", f.style) }),
            Variant::Tags(t) => Value::Array(t.iter().map(|s| json!(s)).collect()),
            Variant::Attributes(a) => {
                let mut m = Map::new();
                for (k, v) in a.iter() {
                    m.insert(k.clone(), self.enc(v, None));
                }
                Value::Object(m)
            }
            Variant::ContentId(c) => json!(c.as_str()),
            Variant::Content(c) => c.as_uri().map(|u| json!(u)).unwrap_or(Value::Null),
            Variant::Faces(f) => {
                let names = [("Right", f.right()), ("Top", f.top()), ("Back", f.back()), ("Left", f.left()), ("Bottom", f.bottom()), ("Front", f.front())];
                json!(names.iter().filter(|(_, on)| *on).map(|(n, _)| *n).collect::<Vec<_>>())
            }
            Variant::Axes(a) => {
                let names = [("X", a.x()), ("Y", a.y()), ("Z", a.z())];
                json!(names.iter().filter(|(_, on)| *on).map(|(n, _)| *n).collect::<Vec<_>>())
            }
            Variant::PhysicalProperties(PhysicalProperties::Default) => json!("Default"),
            Variant::PhysicalProperties(PhysicalProperties::Custom(c)) => json!({
                "density": rn(c.density() as f64), "friction": rn(c.friction() as f64),
                "elasticity": rn(c.elasticity() as f64), "frictionWeight": rn(c.friction_weight() as f64),
                "elasticityWeight": rn(c.elasticity_weight() as f64), "acousticAbsorption": rn(c.acoustic_absorption() as f64),
            }),
            Variant::BinaryString(b) => json!(format!("<binary {} bytes>", AsRef::<[u8]>::as_ref(b).len())),
            Variant::SharedString(_) => json!("<shared string>"),
            other => {
                let s = format!("{other:?}");
                json!(s.chars().take(120).collect::<String>())
            }
        }
    }
}

fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => 0.0,
    }
}

fn nums(v: &Value) -> Vec<f64> {
    match v {
        Value::Array(a) => a.iter().map(num).collect(),
        Value::String(s) => s.split(|c: char| c == ',' || c.is_whitespace()).filter(|x| !x.is_empty()).map(|x| x.parse().unwrap_or(0.0)).collect(),
        Value::Object(o) => ["x", "y", "z"].iter().filter_map(|k| o.get(*k).or_else(|| o.get(&k.to_uppercase()))).map(num).collect(),
        Value::Number(_) => vec![num(v)],
        _ => vec![],
    }
}

fn to_v3(v: &Value) -> Vector3 {
    let n = nums(v);
    if n.len() == 1 {
        return Vector3::new(n[0] as f32, n[0] as f32, n[0] as f32);
    }
    let g = |i: usize| n.get(i).copied().unwrap_or(0.0) as f32;
    Vector3::new(g(0), g(1), g(2))
}

fn to_color(v: &Value) -> R<Color3> {
    if let Value::String(s) = v {
        let s = s.trim();
        if let Some(h) = s.strip_prefix('#') {
            let h = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
            let p = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0) as f32 / 255.0;
            return Ok(Color3::new(p(0), p(2), p(4)));
        }
        if !s.contains(',') {
            let b = BrickColor::from_name(s).ok_or_else(|| format!("unknown color '{s}'"))?;
            let c = b.to_color3uint8();
            return Ok(Color3::new(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0));
        }
    }
    let n = nums(v);
    if n.len() < 3 {
        return Err(format!("bad color {v}"));
    }
    let scale = if n.iter().any(|x| *x > 1.0) { 255.0 } else { 1.0 };
    Ok(Color3::new((n[0] / scale) as f32, (n[1] / scale) as f32, (n[2] / scale) as f32))
}

fn to_cframe(v: &Value, cur: Option<&CFrame>) -> CFrame {
    let keep = cur.map(|c| m3_of(&c.orientation)).unwrap_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let n = nums(v);
    if v.is_array() && n.len() == 12 {
        let f = |i: usize| n[i] as f32;
        return CFrame::new(
            Vector3::new(f(0), f(1), f(2)),
            Matrix3::new(Vector3::new(f(3), f(4), f(5)), Vector3::new(f(6), f(7), f(8)), Vector3::new(f(9), f(10), f(11))),
        );
    }
    if v.is_array() {
        return CFrame::new(to_v3(v), matrix3_of(&keep));
    }
    let pos = v
        .get("pos")
        .map(to_v3)
        .or_else(|| cur.map(|c| c.position))
        .unwrap_or_else(|| Vector3::new(0.0, 0.0, 0.0));
    let p = [pos.x as f64, pos.y as f64, pos.z as f64];
    let rot = if let Some(t) = v.get("lookAt") {
        let t = to_v3(t);
        look_at(p, [t.x as f64, t.y as f64, t.z as f64])
    } else if let Some(r) = v.get("rot") {
        let r = nums(r);
        from_orientation([0, 1, 2].map(|i| r.get(i).copied().unwrap_or(0.0)))
    } else {
        keep
    };
    CFrame::new(pos, matrix3_of(&rot))
}

fn to_enum(v: &Value, enum_name: &str) -> R<Enum> {
    let e = db().enums.get(enum_name).ok_or_else(|| format!("unknown enum {enum_name}"))?;
    match v {
        Value::Number(_) => Ok(Enum::from_u32(num(v) as u32)),
        Value::String(s) => {
            let name = s.rsplit('.').next().unwrap_or(s).to_lowercase();
            e.items
                .iter()
                .find(|(k, _)| k.to_lowercase() == name)
                .map(|(_, val)| Enum::from_u32(*val))
                .ok_or_else(|| {
                    let mut names: Vec<&str> = e.items.keys().copied().collect();
                    names.sort();
                    names.truncate(40);
                    format!("bad {enum_name} value {s} (valid: {})", names.join(", "))
                })
        }
        _ => Err(format!("bad {enum_name} value {v}")),
    }
}

fn to_font(v: &Value) -> Font {
    let family = |s: &str| {
        if s.starts_with("rbxasset") {
            s.to_string()
        } else {
            format!("rbxasset://fonts/families/{s}.json")
        }
    };
    match v {
        Value::String(s) => Font::new(&family(s), FontWeight::Regular, FontStyle::Normal),
        _ => {
            let fam = v.get("family").and_then(Value::as_str).unwrap_or("SourceSansPro");
            let weight = match v.get("weight").and_then(Value::as_str).unwrap_or("Regular").to_lowercase().as_str() {
                "thin" => FontWeight::Thin,
                "extralight" => FontWeight::ExtraLight,
                "light" => FontWeight::Light,
                "medium" => FontWeight::Medium,
                "semibold" => FontWeight::SemiBold,
                "bold" => FontWeight::Bold,
                "extrabold" => FontWeight::ExtraBold,
                "heavy" => FontWeight::Heavy,
                _ => FontWeight::Regular,
            };
            let style = if v.get("style").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("italic")) {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
            Font::new(&family(fam), weight, style)
        }
    }
}

fn type_named(t: &str) -> Option<VariantType> {
    Some(match t {
        "Vector3" => VariantType::Vector3,
        "Vector2" => VariantType::Vector2,
        "Color3" => VariantType::Color3,
        "CFrame" => VariantType::CFrame,
        "UDim2" => VariantType::UDim2,
        "UDim" => VariantType::UDim,
        "BrickColor" => VariantType::BrickColor,
        "NumberRange" => VariantType::NumberRange,
        "NumberSequence" => VariantType::NumberSequence,
        "ColorSequence" => VariantType::ColorSequence,
        "Font" => VariantType::Font,
        "Instance" => VariantType::Ref,
        "string" | "String" => VariantType::String,
        "number" | "Number" | "double" => VariantType::Float64,
        "int" => VariantType::Int32,
        "bool" | "boolean" => VariantType::Bool,
        _ => return None,
    })
}

impl Doc {
    /// Decode a JSON value for a property of type `ty`.
    fn dec(&self, v: &Value, ty: VariantType, enum_name: Option<&str>, cur: Option<&Variant>) -> R<Variant> {
        if let Some(t) = v.get("$type").and_then(Value::as_str) {
            let inner = v.get("value").unwrap_or(v);
            if let Some(rest) = t.strip_prefix("Enum").filter(|_| t != "Enum") {
                return Ok(Variant::Enum(to_enum(inner, rest.trim_start_matches('.'))?));
            }
            let ty = type_named(t).ok_or_else(|| format!("unknown $type {t}"))?;
            return self.dec(inner, ty, None, None);
        }
        let bad = || format!("cannot use {v} as {ty:?}");
        Ok(match ty {
            VariantType::Bool => Variant::Bool(match v {
                Value::Bool(b) => *b,
                Value::String(s) => s.eq_ignore_ascii_case("true"),
                _ => num(v) != 0.0,
            }),
            VariantType::String => Variant::String(match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
            VariantType::Int32 => Variant::Int32(num(v) as i32),
            VariantType::Int64 => Variant::Int64(num(v) as i64),
            VariantType::Float32 => Variant::Float32(num(v) as f32),
            VariantType::Float64 => Variant::Float64(num(v)),
            VariantType::Vector3 => Variant::Vector3(to_v3(v)),
            VariantType::Vector2 => {
                let n = nums(v);
                Variant::Vector2(Vector2::new(*n.first().unwrap_or(&0.0) as f32, *n.get(1).or(n.first()).unwrap_or(&0.0) as f32))
            }
            VariantType::Vector3int16 => {
                let n = nums(v);
                let g = |i: usize| n.get(i).copied().unwrap_or(0.0) as i16;
                Variant::Vector3int16(Vector3int16::new(g(0), g(1), g(2)))
            }
            VariantType::Vector2int16 => {
                let n = nums(v);
                let g = |i: usize| n.get(i).copied().unwrap_or(0.0) as i16;
                Variant::Vector2int16(Vector2int16::new(g(0), g(1)))
            }
            VariantType::Color3 => Variant::Color3(to_color(v)?),
            VariantType::Color3uint8 => {
                let c = to_color(v)?;
                let b = |x: f32| (x * 255.0).round().clamp(0.0, 255.0) as u8;
                Variant::Color3uint8(Color3uint8::new(b(c.r), b(c.g), b(c.b)))
            }
            VariantType::CFrame => {
                let c = match cur {
                    Some(Variant::CFrame(c)) => Some(c),
                    _ => None,
                };
                Variant::CFrame(to_cframe(v, c))
            }
            VariantType::OptionalCFrame => {
                if v.is_null() || v == "$nil" {
                    Variant::OptionalCFrame(None)
                } else {
                    let c = match cur {
                        Some(Variant::OptionalCFrame(Some(c))) => Some(c),
                        _ => None,
                    };
                    Variant::OptionalCFrame(Some(to_cframe(v, c)))
                }
            }
            VariantType::UDim => {
                let n = nums(v);
                Variant::UDim(UDim::new(*n.first().unwrap_or(&0.0) as f32, *n.get(1).unwrap_or(&0.0) as i32))
            }
            VariantType::UDim2 => {
                let n = nums(v);
                if n.len() == 2 {
                    Variant::UDim2(UDim2::new(UDim::new(n[0] as f32, 0), UDim::new(n[1] as f32, 0)))
                } else if n.len() == 4 {
                    Variant::UDim2(UDim2::new(UDim::new(n[0] as f32, n[1] as i32), UDim::new(n[2] as f32, n[3] as i32)))
                } else {
                    return Err(bad());
                }
            }
            VariantType::Enum => Variant::Enum(to_enum(v, enum_name.ok_or_else(bad)?)?),
            VariantType::BrickColor => Variant::BrickColor(match v {
                Value::Number(_) => BrickColor::from_number(num(v) as u16).ok_or_else(bad)?,
                Value::String(s) => BrickColor::from_name(s).ok_or_else(|| format!("unknown BrickColor '{s}'"))?,
                _ => return Err(bad()),
            }),
            VariantType::NumberRange => {
                let n = nums(v);
                let a = *n.first().unwrap_or(&0.0) as f32;
                Variant::NumberRange(NumberRange::new(a, n.get(1).map(|x| *x as f32).unwrap_or(a)))
            }
            VariantType::NumberSequence => {
                let kps = match v {
                    Value::Number(_) => {
                        let x = num(v) as f32;
                        vec![NumberSequenceKeypoint::new(0.0, x, 0.0), NumberSequenceKeypoint::new(1.0, x, 0.0)]
                    }
                    Value::Array(a) if a.len() == 2 && a.iter().all(Value::is_number) => vec![
                        NumberSequenceKeypoint::new(0.0, num(&a[0]) as f32, 0.0),
                        NumberSequenceKeypoint::new(1.0, num(&a[1]) as f32, 0.0),
                    ],
                    Value::Array(a) => a
                        .iter()
                        .map(|k| {
                            let n = nums(k);
                            NumberSequenceKeypoint::new(
                                *n.first().unwrap_or(&0.0) as f32,
                                *n.get(1).unwrap_or(&0.0) as f32,
                                *n.get(2).unwrap_or(&0.0) as f32,
                            )
                        })
                        .collect(),
                    _ => return Err(bad()),
                };
                Variant::NumberSequence(NumberSequence { keypoints: kps })
            }
            VariantType::ColorSequence => {
                let kps = match v {
                    Value::Array(a) if a.first().is_some_and(|k| k.as_array().is_some_and(|x| x.len() == 2)) => a
                        .iter()
                        .map(|k| Ok(ColorSequenceKeypoint::new(num(&k[0]) as f32, to_color(&k[1])?)))
                        .collect::<R<Vec<_>>>()?,
                    Value::Array(a) if a.len() == 2 => {
                        vec![ColorSequenceKeypoint::new(0.0, to_color(&a[0])?), ColorSequenceKeypoint::new(1.0, to_color(&a[1])?)]
                    }
                    _ => {
                        let c = to_color(v)?;
                        vec![ColorSequenceKeypoint::new(0.0, c), ColorSequenceKeypoint::new(1.0, c)]
                    }
                };
                Variant::ColorSequence(ColorSequence { keypoints: kps })
            }
            VariantType::Rect => {
                let n = nums(v);
                let g = |i: usize| n.get(i).copied().unwrap_or(0.0) as f32;
                Variant::Rect(Rect::new(Vector2::new(g(0), g(1)), Vector2::new(g(2), g(3))))
            }
            VariantType::Ref => {
                if v.is_null() || v == "$nil" {
                    Variant::Ref(Ref::none())
                } else {
                    Variant::Ref(self.resolve(v.as_str().ok_or_else(bad)?)?)
                }
            }
            VariantType::Font => Variant::Font(to_font(v)),
            VariantType::Tags => Variant::Tags(Tags::from(
                v.as_array().ok_or_else(bad)?.iter().filter_map(|t| t.as_str().map(String::from)).collect::<Vec<_>>(),
            )),
            VariantType::ContentId => Variant::ContentId(ContentId::from(v.as_str().ok_or_else(bad)?)),
            VariantType::Content => Variant::Content(Content::from(v.as_str().ok_or_else(bad)?)),
            VariantType::Faces | VariantType::Axes => {
                let names: Vec<String> = match v {
                    Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_lowercase)).collect(),
                    Value::String(s) => s.split(|c: char| c == ',' || c.is_whitespace()).filter(|x| !x.is_empty()).map(str::to_lowercase).collect(),
                    _ => return Err(bad()),
                };
                let mut bits = 0u8;
                for n in &names {
                    let bit = if ty == VariantType::Faces {
                        match n.as_str() { "right" => 1, "top" => 2, "back" => 4, "left" => 8, "bottom" => 16, "front" => 32, _ => return Err(format!("unknown face '{n}' (Right, Top, Back, Left, Bottom, Front)")) }
                    } else {
                        match n.as_str() { "x" => 1, "y" => 2, "z" => 4, _ => return Err(format!("unknown axis '{n}' (X, Y, Z)")) }
                    };
                    bits |= bit;
                }
                if ty == VariantType::Faces {
                    Variant::Faces(Faces::from_bits(bits).ok_or_else(bad)?)
                } else {
                    Variant::Axes(Axes::from_bits(bits).ok_or_else(bad)?)
                }
            }
            VariantType::PhysicalProperties => {
                if v.is_null() || v == "$nil" || v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("default")) {
                    Variant::PhysicalProperties(PhysicalProperties::Default)
                } else {
                    let cur = match cur {
                        Some(Variant::PhysicalProperties(PhysicalProperties::Custom(c))) => Some(*c),
                        _ => None,
                    };
                    let g = |k: &str, d: f32| v.get(k).map(|x| num(x) as f32).unwrap_or(d);
                    let n = nums(v);
                    let (de, fr, el) = if v.is_array() {
                        (n.first().copied().unwrap_or(0.7) as f32, n.get(1).copied().unwrap_or(0.3) as f32, n.get(2).copied().unwrap_or(0.5) as f32)
                    } else {
                        (
                            g("density", cur.map_or(0.7, |c| c.density())),
                            g("friction", cur.map_or(0.3, |c| c.friction())),
                            g("elasticity", cur.map_or(0.5, |c| c.elasticity())),
                        )
                    };
                    Variant::PhysicalProperties(PhysicalProperties::Custom(CustomPhysicalProperties::new(
                        de,
                        fr,
                        el,
                        g("frictionWeight", cur.map_or(1.0, |c| c.friction_weight())),
                        g("elasticityWeight", cur.map_or(1.0, |c| c.elasticity_weight())),
                        g("acousticAbsorption", cur.map_or(1.0, |c| c.acoustic_absorption())),
                    )))
                }
            }
            other => return Err(format!("setting {other:?} values is not supported headless; use Studio")),
        })
    }

    fn dec_attr(&self, v: &Value) -> R<Variant> {
        if v.get("$type").is_some() {
            return self.dec(v, VariantType::String, None, None);
        }
        Ok(match v {
            Value::Bool(b) => Variant::Bool(*b),
            Value::Number(_) => Variant::Float64(num(v)),
            Value::String(s) => Variant::String(s.clone()),
            Value::Array(a) if a.len() == 3 && a.iter().all(Value::is_number) => Variant::Vector3(to_v3(v)),
            Value::Array(a) if a.len() == 2 && a.iter().all(Value::is_number) => {
                Variant::Vector2(Vector2::new(num(&a[0]) as f32, num(&a[1]) as f32))
            }
            _ => return Err(format!("cannot store {v} as an attribute")),
        })
    }
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

const COMMON_BY_CLASS: &[(&str, &[&str])] = &[
    ("BasePart", &["Position", "Size", "Orientation", "Color", "Material", "Transparency", "Anchored", "CanCollide", "Shape"]),
    ("Model", &["PrimaryPart", "WorldPivot"]),
    ("GuiObject", &["Position", "Size", "AnchorPoint", "Visible", "BackgroundColor3", "BackgroundTransparency", "ZIndex", "LayoutOrder", "Text", "TextColor3", "TextSize", "Image"]),
    ("LayerCollector", &["Enabled", "ResetOnSpawn", "ZIndexBehavior"]),
    ("LuaSourceContainer", &["Enabled", "Disabled", "RunContext"]),
    ("Light", &["Brightness", "Color", "Range", "Enabled"]),
    ("Sound", &["SoundId", "Volume", "Looped", "Playing", "PlaybackSpeed"]),
    ("Humanoid", &["Health", "MaxHealth", "WalkSpeed", "JumpPower", "RigType", "DisplayName"]),
    ("ValueBase", &["Value"]),
    ("Decal", &["Texture", "Transparency", "Face", "Color3"]),
    ("MeshPart", &["MeshId", "TextureID"]),
    ("Attachment", &["Position", "Orientation"]),
    ("Constraint", &["Attachment0", "Attachment1", "Enabled"]),
    ("JointInstance", &["Part0", "Part1", "C0", "C1"]),
    ("ParticleEmitter", &["Texture", "Rate", "Lifetime", "Speed", "Color", "Size", "Transparency", "Enabled"]),
    ("Camera", &["CFrame", "FieldOfView", "CameraType"]),
    ("Lighting", &["ClockTime", "Brightness", "Ambient", "OutdoorAmbient", "Technology", "FogEnd"]),
];

impl Doc {
    fn cframe_of(&self, r: Ref) -> CFrame {
        match self.dom.get_by_ref(r).and_then(|i| i.properties.get(&"CFrame".into())) {
            Some(Variant::CFrame(c)) => *c,
            _ => CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
        }
    }

    /// Value of a property: stored, or the class default.
    fn read_prop(&self, r: Ref, name: &str) -> Option<Value> {
        let inst = self.dom.get_by_ref(r)?;
        let class = inst.class.as_str();
        // Position / Orientation of parts and attachments live in CFrame.
        if (name == "Position" || name == "Orientation") && (is_a(class, "BasePart") || is_a(class, "Attachment")) {
            let cf = if is_a(class, "BasePart") {
                self.cframe_of(r)
            } else {
                match inst.properties.get(&"CFrame".into()) {
                    Some(Variant::CFrame(c)) => *c,
                    _ => CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
                }
            };
            if name == "Position" {
                return Some(v3(&cf.position));
            }
            let o = to_orientation(&m3_of(&cf.orientation));
            return Some(json!([rn(o[0]), rn(o[1]), rn(o[2])]));
        }
        if name == "WorldPivot" && is_a(class, "Model") {
            return self.pivot_of(r).map(|c| cf_json(&c));
        }
        let desc = prop_desc(class, name);
        let canon = desc.map(|d| d.name).unwrap_or(name);
        let enum_name = enum_name_for(class, canon);
        let stored = inst.properties.get(&canon.into()).or_else(|| {
            // stored under its serialized name (older files)
            let ser = desc.and_then(|d| match &d.kind {
                PropertyKind::Canonical { serialization: PropertySerialization::SerializesAs(s) } => Some(*s),
                _ => None,
            })?;
            inst.properties.get(&ser.into())
        });
        if let Some(v) = stored {
            return Some(self.enc(v, enum_name));
        }
        let cd = class_desc(class)?;
        let def = db().find_default_property(cd, canon)?;
        Some(self.enc(def, enum_name))
    }

    fn all_prop_names(&self, class: &str) -> Vec<String> {
        let d = db();
        let Some(c) = d.classes.get(class) else { return vec![] };
        let mut out = vec![];
        for cls in d.superclasses_iter(c) {
            let mut names: Vec<&str> = cls
                .properties
                .values()
                .filter(|p| matches!(p.kind, PropertyKind::Canonical { .. }))
                .filter(|p| !matches!(p.scriptability, Scriptability::None))
                .map(|p| p.name)
                .filter(|n| n.chars().next().is_some_and(char::is_uppercase))
                .collect();
            names.sort_unstable();
            out.extend(names.into_iter().map(String::from));
        }
        out.dedup();
        out
    }

    fn describe_detail(&self, r: Ref, props: Option<&Value>, detail: bool) -> Value {
        if !detail {
            return self.describe(r, props);
        }
        let mut rec = self.describe(r, Some(&json!("*")));
        rec["id"] = json!(r.to_string());
        rec
    }

    fn describe(&self, r: Ref, props: Option<&Value>) -> Value {
        let inst = self.dom.get_by_ref(r).expect("valid ref");
        let class = inst.class.to_string();
        let names: Vec<String> = match props {
            Some(Value::String(s)) if s == "*" => self.all_prop_names(&class),
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => COMMON_BY_CLASS
                .iter()
                .filter(|(base, _)| is_a(&class, base))
                .flat_map(|(_, ps)| ps.iter().map(|s| s.to_string()))
                .collect(),
        };
        let mut out = Map::new();
        for n in names {
            if n == "Name" || n == "ClassName" || n == "Parent" {
                continue;
            }
            if let Some(v) = self.read_prop(r, &n) {
                if !v.is_null() {
                    out.insert(n, v);
                }
            }
        }
        let mut rec = json!({ "path": self.path_of(r), "class": class });
        if !out.is_empty() {
            rec["props"] = Value::Object(out);
        }
        if let Some(Variant::Attributes(a)) = inst.properties.get(&"Attributes".into()) {
            if !a.is_empty() {
                rec["attrs"] = self.enc(&Variant::Attributes(a.clone()), None);
            }
        }
        if let Some(Variant::Tags(t)) = inst.properties.get(&"Tags".into()) {
            if !t.is_empty() {
                rec["tags"] = json!(t.iter().collect::<Vec<_>>());
            }
        }
        if !inst.children().is_empty() {
            rec["children"] = json!(inst.children().len());
            let mut by: std::collections::BTreeMap<String, usize> = Default::default();
            for c in inst.children() {
                if let Some(ci) = self.dom.get_by_ref(*c) {
                    *by.entry(ci.class.to_string()).or_default() += 1;
                }
            }
            if by.len() <= 12 {
                rec["childClasses"] = json!(by);
            }
        }
        if is_script(&class) {
            rec["lines"] = json!(self.source(r).lines().count().max(1));
        }
        rec
    }

    fn put(&mut self, r: Ref, name: &str, v: Variant) {
        if let Some(i) = self.dom.get_by_ref_mut(r) {
            i.properties.insert(name.into(), v);
        }
    }

    fn set_prop(&mut self, r: Ref, key: &str, v: &Value) -> R<()> {
        let class = self.class_of(r).to_string();
        if let Some(attr) = key.strip_prefix('@') {
            let inst = self.dom.get_by_ref_mut(r).expect("valid ref");
            let mut attrs = match inst.properties.get(&"Attributes".into()) {
                Some(Variant::Attributes(a)) => a.clone(),
                _ => Default::default(),
            };
            if v == "$nil" || v.is_null() {
                attrs.remove(attr);
            } else {
                let val = self.dec_attr(v)?;
                attrs.insert(attr.to_string(), val);
            }
            self.put(r, "Attributes", Variant::Attributes(attrs));
            return Ok(());
        }
        if matches!(key, "$tags" | "$addTags" | "$removeTags") {
            let given: Vec<String> = v.as_array().ok_or("tags must be an array")?.iter().filter_map(|t| t.as_str().map(String::from)).collect();
            let inst = self.dom.get_by_ref(r).expect("valid ref");
            let mut cur: Vec<String> = match inst.properties.get(&"Tags".into()) {
                Some(Variant::Tags(t)) => t.iter().map(String::from).collect(),
                _ => vec![],
            };
            match key {
                "$tags" => cur = given,
                "$addTags" => {
                    for t in given {
                        if !cur.contains(&t) {
                            cur.push(t);
                        }
                    }
                }
                _ => cur.retain(|t| !given.contains(t)),
            }
            self.put(r, "Tags", Variant::Tags(Tags::from(cur)));
            return Ok(());
        }
        match key {
            "Name" => {
                let n = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
                self.dom.get_by_ref_mut(r).expect("valid ref").name = n;
                self.touch();
                return Ok(());
            }
            "Parent" => {
                let p = self.resolve(v.as_str().ok_or("Parent must be a path")?)?;
                if p == r || self.dom.descendants_of(r).any(|i| i.referent() == p) {
                    return Err("cannot parent an instance into itself".into());
                }
                self.dom.transfer_within(r, p);
                self.touch();
                return Ok(());
            }
            "Pivot" => return self.pivot_to(r, v),
            "Scale" => return self.scale_to(r, num(v)),
            _ => {}
        }
        if (key == "Position" || key == "Orientation") && (is_a(&class, "BasePart") || is_a(&class, "Attachment")) {
            let cur = match self.dom.get_by_ref(r).and_then(|i| i.properties.get(&"CFrame".into())) {
                Some(Variant::CFrame(c)) => *c,
                _ => CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
            };
            let new = if key == "Position" {
                CFrame::new(to_v3(v), cur.orientation)
            } else {
                let n = nums(v);
                CFrame::new(cur.position, matrix3_of(&from_orientation([0, 1, 2].map(|i| n.get(i).copied().unwrap_or(0.0)))))
            };
            self.put(r, "CFrame", Variant::CFrame(new));
            return Ok(());
        }
        let desc = prop_desc(&class, key).ok_or_else(|| format!("{class} has no property '{key}'"))?;
        if matches!(desc.scriptability, Scriptability::None | Scriptability::Read) && desc.name != "Source" {
            return Err(format!("{class}.{} is read-only", desc.name));
        }
        let enum_name = match &desc.data_type {
            DataType::Enum(n) => Some(*n),
            _ => None,
        };
        let cur = self.dom.get_by_ref(r).and_then(|i| i.properties.get(&desc.name.into())).cloned();
        let val = self.dec(v, desc.data_type.ty(), enum_name, cur.as_ref())?;
        if cur.as_ref().is_some_and(|c| *c == val || self.enc(c, enum_name) == self.enc(&val, enum_name)) {
            return Ok(()); // unchanged: no write, no drift
        }
        match &desc.kind {
            // e.g. BrickColor -> Color, Font -> FontFace: files store the new property
            PropertyKind::Canonical { serialization: PropertySerialization::Migrate(m) } => {
                let new_name = *m.new_property_names().first().ok_or("bad migration")?;
                let new_val = m.perform(&val).map_err(|e| format!("{class}.{}: {e}", desc.name))?;
                self.put(r, new_name, new_val);
            }
            PropertyKind::Canonical { serialization: PropertySerialization::DoesNotSerialize } => {
                return Err(format!("{class}.{} is not stored in place files; set it in Studio", desc.name));
            }
            _ => self.put(r, desc.name, val),
        }
        Ok(())
    }

    // ---- pivots ----------------------------------------------------------

    /// A part's pivot: CFrame * PivotOffset.
    fn part_pivot(&self, r: Ref) -> CFrame {
        let cf = self.cframe_of(r);
        match self.dom.get_by_ref(r).and_then(|i| i.properties.get(&"PivotOffset".into())) {
            Some(Variant::CFrame(off)) => cf_mul(&cf, off),
            _ => cf,
        }
    }

    fn pivot_of(&self, r: Ref) -> Option<CFrame> {
        let inst = self.dom.get_by_ref(r)?;
        if is_a(&inst.class, "BasePart") {
            return Some(self.part_pivot(r));
        }
        if !is_a(&inst.class, "Model") {
            return None;
        }
        if let Some(Variant::OptionalCFrame(Some(c))) = inst.properties.get(&"WorldPivotData".into()) {
            return Some(*c);
        }
        if let Some(Variant::Ref(p)) = inst.properties.get(&"PrimaryPart".into()) {
            if p.is_some() && self.dom.get_by_ref(*p).is_some() {
                return Some(self.part_pivot(*p));
            }
        }
        // like Studio: the centre of the parts' world bounding box
        let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
        for d in self.descendants(r).into_iter().filter(|d| is_a(self.class_of(*d), "BasePart")) {
            let c = self.cframe_of(d);
            let size = match self.dom.get_by_ref(d).and_then(|i| i.properties.get(&"Size".into())) {
                Some(Variant::Vector3(v)) => [v.x as f64, v.y as f64, v.z as f64],
                _ => [4.0, 1.0, 2.0],
            };
            let m = m3_of(&c.orientation);
            let p = [c.position.x as f64, c.position.y as f64, c.position.z as f64];
            for i in 0..3 {
                let ext: f64 = (0..3).map(|k| m[i][k].abs() * size[k] / 2.0).sum();
                lo[i] = lo[i].min(p[i] - ext);
                hi[i] = hi[i].max(p[i] + ext);
            }
        }
        if lo[0] > hi[0] {
            return Some(CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()));
        }
        let c = [0, 1, 2].map(|i| ((lo[i] + hi[i]) / 2.0) as f32);
        Some(CFrame::new(Vector3::new(c[0], c[1], c[2]), Matrix3::identity()))
    }

    fn pivot_to(&mut self, r: Ref, v: &Value) -> R<()> {
        let old = self.pivot_of(r).ok_or_else(|| format!("{} has no pivot", self.path_of(r)))?;
        let new = to_cframe(v, Some(&old));
        let (om, nm) = (m3_of(&old.orientation), m3_of(&new.orientation));
        let delta = mul(&nm, &transpose(&om)); // rotation new * old^-1
        let op = [old.position.x as f64, old.position.y as f64, old.position.z as f64];
        let np = [new.position.x as f64, new.position.y as f64, new.position.z as f64];
        let mv = |c: &CFrame| -> CFrame {
            let rel = [c.position.x as f64 - op[0], c.position.y as f64 - op[1], c.position.z as f64 - op[2]];
            let p = apply(&delta, rel);
            let rot = mul(&delta, &m3_of(&c.orientation));
            CFrame::new(Vector3::new((p[0] + np[0]) as f32, (p[1] + np[1]) as f32, (p[2] + np[2]) as f32), matrix3_of(&rot))
        };
        let mut targets: Vec<Ref> = vec![];
        if is_a(self.class_of(r), "BasePart") {
            targets.push(r);
        }
        targets.extend(self.descendants(r).into_iter().filter(|d| is_a(self.class_of(*d), "BasePart")));
        for t in targets {
            let c = mv(&self.cframe_of(t));
            self.put(t, "CFrame", Variant::CFrame(c));
        }
        if is_a(self.class_of(r), "Model") {
            self.put(r, "WorldPivotData", Variant::OptionalCFrame(Some(new)));
        }
        Ok(())
    }

    // ---- scale -----------------------------------------------------------

    /// Model:ScaleTo, done on the file: parts, attachments, joints, meshes,
    /// effects, lights and humanoids scale about the model's pivot.
    fn scale_to(&mut self, r: Ref, target: f64) -> R<()> {
        if !is_a(self.class_of(r), "Model") {
            return Err(format!("Scale works on models; {} is a {}", self.path_of(r), self.class_of(r)));
        }
        if !(target > 0.0 && target.is_finite()) {
            return Err("Scale must be a positive number".into());
        }
        let cur = match self.dom.get_by_ref(r).and_then(|i| i.properties.get(&"Scale".into()).or_else(|| i.properties.get(&"ScaleFactor".into()))) {
            Some(Variant::Float32(x)) if *x > 0.0 => *x as f64,
            _ => 1.0,
        };
        let f = target / cur;
        if (f - 1.0).abs() < 1e-9 {
            return Ok(());
        }
        let pivot = self.pivot_of(r).unwrap_or(CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()));
        let pp = [pivot.position.x as f64, pivot.position.y as f64, pivot.position.z as f64];
        let ff = f as f32;
        let sv = |v: &Vector3| Vector3::new(v.x * ff, v.y * ff, v.z * ff);
        let scf = |c: &CFrame| CFrame::new(sv(&c.position), c.orientation);
        let about = |c: &Vector3| {
            let p = [0, 1, 2].map(|i| pp[i] + ([c.x, c.y, c.z][i] as f64 - pp[i]) * f);
            Vector3::new(p[0] as f32, p[1] as f32, p[2] as f32)
        };
        for d in self.descendants(r) {
            let class = self.class_of(d).to_string();
            let inst = self.dom.get_by_ref_mut(d).expect("valid");
            let props = &mut inst.properties;
            let mut scale_f32 = |k: &str| {
                if let Some(Variant::Float32(x)) = props.get_mut(&k.into()) {
                    *x *= ff;
                }
            };
            if is_a(&class, "Light") {
                scale_f32("Range");
            } else if class == "Fire" || class == "Smoke" {
                scale_f32("Size");
            } else if class == "Beam" {
                for k in ["Width0", "Width1", "CurveSize0", "CurveSize1"] {
                    scale_f32(k);
                }
            } else if class == "Humanoid" {
                scale_f32("HipHeight");
            } else if is_a(&class, "BasePart") {
                if let Some(Variant::CFrame(c)) = props.get_mut(&"CFrame".into()) {
                    c.position = about(&c.position);
                }
                let size = match props.get(&"Size".into()) {
                    Some(Variant::Vector3(v)) => *v,
                    _ => Vector3::new(4.0, 1.0, 2.0),
                };
                props.insert("Size".into(), Variant::Vector3(sv(&size)));
                if let Some(Variant::CFrame(c)) = props.get_mut(&"PivotOffset".into()) {
                    *c = scf(c);
                }
            } else if is_a(&class, "Attachment") {
                if let Some(Variant::CFrame(c)) = props.get_mut(&"CFrame".into()) {
                    *c = scf(c);
                }
            } else if is_a(&class, "JointInstance") {
                for k in ["C0", "C1"] {
                    if let Some(Variant::CFrame(c)) = props.get_mut(&k.into()) {
                        *c = scf(c);
                    }
                }
            } else if is_a(&class, "DataModelMesh") {
                for k in ["Scale", "Offset"] {
                    if let Some(Variant::Vector3(v)) = props.get_mut(&k.into()) {
                        *v = sv(v);
                    }
                }
            } else if is_a(&class, "Model") {
                if let Some(Variant::OptionalCFrame(Some(c))) = props.get_mut(&"WorldPivotData".into()) {
                    c.position = about(&c.position);
                }
            } else if class == "ParticleEmitter" {
                if let Some(Variant::NumberSequence(sq)) = props.get_mut(&"Size".into()) {
                    for k in &mut sq.keypoints {
                        k.value *= ff;
                        k.envelope *= ff;
                    }
                }
            }
        }
        self.put(r, "Scale", Variant::Float32(target as f32));
        Ok(())
    }

    // ---- scripts ---------------------------------------------------------

    fn source(&self, r: Ref) -> String {
        match self.dom.get_by_ref(r).and_then(|i| i.properties.get(&"Source".into())) {
            Some(Variant::String(s)) => s.clone(),
            Some(Variant::BinaryString(b)) => String::from_utf8_lossy(b.as_ref()).into_owned(),
            _ => String::new(),
        }
    }

    fn script_at(&mut self, path: &str, class: Option<&str>) -> R<(Ref, bool)> {
        if let Ok(r) = self.resolve(path) {
            let c = self.class_of(r);
            if !is_script(c) {
                return Err(format!("{} is a {c}, not a script", self.path_of(r)));
            }
            return Ok((r, false));
        }
        let class = class.ok_or_else(|| format!("script not found: {path} (give class to create it)"))?;
        if !is_script(class) {
            return Err(format!("{class} is not a script class"));
        }
        let mut segs = split_path(path);
        let name = segs.pop().ok_or("empty path")?;
        if segs.first().is_some_and(|s| s.eq_ignore_ascii_case("game")) {
            segs.remove(0);
        }
        let mut parent = self.dom.root_ref();
        for s in segs {
            parent = match self.child_named(parent, &s)? {
                Some(c) => c,
                None if parent == self.dom.root_ref() => return Err(format!("no service '{s}'")),
                None => self.dom.insert(parent, InstanceBuilder::new("Folder").with_name(s)),
            };
            self.touch();
        }
        let r = self.dom.insert(parent, InstanceBuilder::new(class).with_name(name).with_property("Source", ""));
        self.touch();
        Ok((r, true))
    }
}

// ---------------------------------------------------------------------------
// Ops
// ---------------------------------------------------------------------------

fn s<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}
fn u(a: &Value, k: &str) -> Option<usize> {
    a.get(k).and_then(Value::as_u64).map(|n| n as usize)
}

fn replace_plain(src: &str, old: &str, new: &str, all: bool) -> String {
    if all { src.replace(old, new) } else { src.replacen(old, new, 1) }
}

impl Doc {
    fn build(&mut self, spec: &Value, parent: Ref) -> R<Ref> {
        let class = s(spec, "class").or_else(|| s(spec, "className")).ok_or("class required")?;
        if class_desc(class).is_none() {
            return Err(format!("unknown class '{class}'"));
        }
        let name = s(spec, "name").unwrap_or(class);
        let r = self.dom.insert(parent, InstanceBuilder::new(class).with_name(name));
        self.touch();
        if is_script(class) {
            self.put(r, "Source", Variant::String(String::new()));
        }
        for ch in spec.get("children").and_then(Value::as_array).into_iter().flatten() {
            self.build(ch, r)?;
        }
        if let Some(props) = spec.get("props").and_then(Value::as_object) {
            let mut pivot = None;
            for (k, v) in props {
                match k.as_str() {
                    "Parent" => {}
                    "Pivot" => pivot = Some(v.clone()),
                    _ => self.set_prop(r, k, v)?,
                }
            }
            if let Some(p) = pivot {
                self.pivot_to(r, &p)?;
            }
        }
        Ok(r)
    }

    fn op(&mut self, op: &str, a: &Value) -> R<Value> {
        match op {
            "ping" => Ok(json!({ "pong": true, "dm": "File" })),
            "info" => Ok(self.summary()),
            "tree" => {
                let root = self.resolve(s(a, "path").unwrap_or("game"))?;
                let depth = u(a, "depth").unwrap_or(2);
                let limit = u(a, "limit").unwrap_or(300);
                let class = s(a, "class");
                let name = s(a, "name").map(str::to_lowercase);
                if class.is_some() || name.is_some() {
                    let mut lines = vec![];
                    let mut trunc = false;
                    for d in self.descendants(root) {
                        let i = self.dom.get_by_ref(d).expect("valid");
                        if class.is_some_and(|c| !is_a(&i.class, c)) {
                            continue;
                        }
                        if name.as_ref().is_some_and(|n| !i.name.to_lowercase().contains(n.as_str())) {
                            continue;
                        }
                        if lines.len() >= limit {
                            trunc = true;
                            break;
                        }
                        lines.push(format!("{} [{}]", self.path_of(d), i.class));
                    }
                    let mut out = json!({ "root": self.path_of(root), "matches": lines });
                    if trunc {
                        out["truncated"] = json!(true);
                    }
                    return Ok(out);
                }
                let mut lines = vec![];
                let mut trunc = false;
                // (ref, depth, k-th sibling with this name)
                let with_k = |kids: &[Ref], lvl: usize| -> Vec<(Ref, usize, usize)> {
                    let mut seen: std::collections::HashMap<&str, usize> = Default::default();
                    let v: Vec<(Ref, usize, usize)> = kids
                        .iter()
                        .map(|c| {
                            let n = self.dom.get_by_ref(*c).map(|i| i.name.as_str()).unwrap_or("");
                            let k = seen.entry(n).or_default();
                            *k += 1;
                            (*c, lvl, *k)
                        })
                        .collect();
                    v.into_iter().rev().collect()
                };
                let mut stack = with_k(self.dom.get_by_ref(root).expect("valid").children(), 0);
                while let Some((r, lvl, k)) = stack.pop() {
                    let i = self.dom.get_by_ref(r).expect("valid");
                    if lines.len() >= limit {
                        trunc = true;
                        break;
                    }
                    let n = i.children().len();
                    let suffix = if k > 1 { format!("#{k}") } else { String::new() };
                    let mut line = format!("{}{}{suffix} [{}]", "  ".repeat(lvl), esc(&i.name), i.class);
                    if n > 0 && lvl + 1 >= depth {
                        line.push_str(&format!(" +{n}"));
                    }
                    lines.push(line);
                    if n > 0 && lvl + 1 < depth {
                        stack.extend(with_k(i.children(), lvl + 1));
                    }
                }
                let mut out = json!({ "root": self.path_of(root), "tree": lines.join("\n") });
                if trunc {
                    out["truncated"] = json!(true);
                }
                Ok(out)
            }
            "find" => {
                let root = self.resolve(s(a, "root").or_else(|| s(a, "path")).unwrap_or("game"))?;
                let limit = u(a, "limit").unwrap_or(200);
                let (class, name, tag, attr) = (s(a, "class"), s(a, "name").map(str::to_lowercase), s(a, "tag"), s(a, "attribute"));
                let mut out = vec![];
                let mut trunc = false;
                for d in self.descendants(root) {
                    let i = self.dom.get_by_ref(d).expect("valid");
                    if class.is_some_and(|c| !is_a(&i.class, c)) || name.as_ref().is_some_and(|n| !i.name.to_lowercase().contains(n.as_str())) {
                        continue;
                    }
                    if let Some(t) = tag {
                        let has = matches!(i.properties.get(&"Tags".into()), Some(Variant::Tags(ts)) if ts.iter().any(|x| x == t));
                        if !has {
                            continue;
                        }
                    }
                    if let Some(at) = attr {
                        let has = matches!(i.properties.get(&"Attributes".into()), Some(Variant::Attributes(x)) if x.get(at).is_some());
                        if !has {
                            continue;
                        }
                    }
                    if out.len() >= limit {
                        trunc = true;
                        break;
                    }
                    out.push(match a.get("props") {
                        Some(p) => self.describe(d, Some(p)),
                        None => json!(format!("{} [{}]", self.path_of(d), i.class)),
                    });
                }
                let mut r = json!({ "count": out.len(), "results": out });
                if trunc {
                    r["truncated"] = json!(true);
                }
                Ok(r)
            }
            "get" => {
                let detail = a.get("detail").and_then(Value::as_bool).unwrap_or(false);
                if a.get("paths").is_none() {
                    let r = self.resolve(s(a, "path").ok_or("give path or paths")?)?;
                    return Ok(self.describe_detail(r, a.get("props"), detail));
                }
                let list = self.need_list(a)?;
                Ok(Value::Array(list.into_iter().map(|r| self.describe_detail(r, a.get("props"), detail)).collect()))
            }
            "set" => {
                let list = self.need_list(a)?;
                let props = a.get("props").and_then(Value::as_object).ok_or("props required")?.clone();
                self.txn(|d| {
                    let mut changed = vec![];
                    for r in list {
                        for (k, v) in &props {
                            if k != "Parent" {
                                d.set_prop(r, k, v)?;
                            }
                        }
                        if let Some(p) = props.get("Parent") {
                            d.set_prop(r, "Parent", p)?;
                        }
                        changed.push(d.path_of(r));
                    }
                    Ok(json!({ "changed": changed, "undo": true }))
                })
            }
            "create" => {
                let items: Vec<Value> = match a.get("items").and_then(Value::as_array) {
                    Some(v) => v.clone(),
                    None => vec![a.clone()],
                };
                let default_parent = s(a, "parent").unwrap_or("Workspace").to_string();
                self.txn(|d| {
                    let mut created = vec![];
                    for it in &items {
                        let parent = d.resolve(s(it, "parent").unwrap_or(&default_parent))?;
                        let r = d.build(it, parent)?;
                        created.push(d.path_of(r));
                    }
                    Ok(json!({ "created": created, "undo": true }))
                })
            }
            "delete" => {
                let list = self.need_list(a)?;
                let root = self.dom.root_ref();
                // name them all before any is gone, so Wall#2 stays Wall#2
                let named: Vec<(Ref, String)> = list.into_iter().map(|r| (r, self.path_of(r))).collect();
                self.txn(|d| {
                    let mut removed = vec![];
                    for (r, path) in named {
                        if d.dom.get_by_ref(r).is_none() {
                            continue; // already gone with an ancestor
                        }
                        if d.dom.get_by_ref(r).is_some_and(|i| i.parent() == root) {
                            return Err(format!("cannot delete the service {}", d.path_of(r)));
                        }
                        removed.push(path);
                        d.dom.destroy(r);
                        d.touch();
                    }
                    Ok(json!({ "removed": removed, "undo": true }))
                })
            }
            "clone" => {
                let src = self.resolve(s(a, "path").ok_or("path required")?)?;
                let parent = match s(a, "parent") {
                    Some(p) => self.resolve(p)?,
                    None => self.dom.get_by_ref(src).expect("valid").parent(),
                };
                let count = u(a, "count").unwrap_or(1).max(1);
                let offset = a.get("offset").map(to_v3);
                let base_name = s(a, "name").map(String::from).unwrap_or_else(|| self.dom.get_by_ref(src).expect("valid").name.clone());
                self.txn(|d| {
                    let base = d.pivot_of(src);
                    let mut created = vec![];
                    for i in 1..=count {
                        let c = d.dom.clone_within(src);
                        d.dom.transfer_within(c, parent);
                        d.dom.get_by_ref_mut(c).expect("clone").name =
                            if count > 1 { format!("{base_name}{i}") } else { base_name.clone() };
                        d.touch();
                        if let (Some(off), Some(b)) = (offset, base) {
                            let k = i as f32;
                            let p = Vector3::new(b.position.x + off.x * k, b.position.y + off.y * k, b.position.z + off.z * k);
                            let target = cf_json(&CFrame::new(p, b.orientation));
                            d.pivot_to(c, &target)?;
                        }
                        created.push(d.path_of(c));
                    }
                    Ok(json!({ "created": created, "undo": true }))
                })
            }
            "script_read" => {
                let r = self.resolve(s(a, "path").ok_or("path required")?)?;
                if !is_script(self.class_of(r)) {
                    return Err(format!("{} is not a script", self.path_of(r)));
                }
                let src = self.source(r);
                let lines: Vec<&str> = src.split('\n').collect();
                let from = u(a, "from").unwrap_or(1).max(1);
                let to = u(a, "to").unwrap_or(from + 1999).min(lines.len());
                let text: Vec<String> = (from..=to).map(|i| format!("{i}\t{}", lines[i - 1])).collect();
                Ok(json!({ "path": self.path_of(r), "class": self.class_of(r), "lines": lines.len(), "from": from, "to": to, "text": text.join("\n") }))
            }
            "script_write" => {
                let src = s(a, "source").ok_or("source required")?.to_string();
                let path = s(a, "path").ok_or("path required")?.to_string();
                let class = s(a, "class").map(String::from);
                self.txn(|d| {
                    let (r, created) = d.script_at(&path, class.as_deref())?;
                    d.put(r, "Source", Variant::String(src.clone()));
                    Ok(json!({ "path": d.path_of(r), "created": created, "lines": src.split('\n').count(), "undo": true }))
                })
            }
            "script_edit" => {
                let edits = a.get("edits").and_then(Value::as_array).ok_or("edits required")?.clone();
                let path = s(a, "path").ok_or("path required")?.to_string();
                let class = s(a, "class").map(String::from);
                self.txn(|d| {
                    let (r, created) = d.script_at(&path, class.as_deref())?;
                    let mut src = if created { String::new() } else { d.source(r) };
                    for (i, e) in edits.iter().enumerate() {
                        let old = s(e, "old").or_else(|| s(e, "old_string")).unwrap_or("");
                        let new = s(e, "new").or_else(|| s(e, "new_string")).unwrap_or("");
                        if old.is_empty() {
                            if !src.is_empty() {
                                return Err(format!("edit {}: empty old only allowed on an empty script", i + 1));
                            }
                            src = new.to_string();
                            continue;
                        }
                        let n = src.matches(old).count();
                        let all = e.get("all").or_else(|| e.get("replace_all")).and_then(Value::as_bool).unwrap_or(false);
                        if n == 0 {
                            return Err(format!("edit {}: old text not found", i + 1));
                        }
                        if n > 1 && !all {
                            return Err(format!("edit {}: old text matches {n} times; add context or set all", i + 1));
                        }
                        src = replace_plain(&src, old, new, all);
                    }
                    let lines = src.split('\n').count();
                    d.put(r, "Source", Variant::String(src));
                    Ok(json!({ "path": d.path_of(r), "created": created, "edits": edits.len(), "lines": lines, "undo": true }))
                })
            }
            "script_list" => {
                let root = self.resolve(s(a, "root").or_else(|| s(a, "path")).unwrap_or("game"))?;
                let limit = u(a, "limit").unwrap_or(1000);
                Ok(Value::Array(
                    self.descendants(root)
                        .into_iter()
                        .filter(|r| is_script(self.class_of(*r)))
                        .take(limit)
                        .map(|r| json!(format!("{} [{}] {}L", self.path_of(r), self.class_of(r), self.source(r).split('\n').count())))
                        .collect(),
                ))
            }
            "grep" => {
                let q = s(a, "query").or_else(|| s(a, "pattern")).ok_or("query required")?;
                let regex = a.get("regex").and_then(Value::as_bool).unwrap_or(false);
                let icase = a.get("ignoreCase").and_then(Value::as_bool).unwrap_or(false);
                let ql = match (regex, icase) {
                    (true, true) => crate::luapat::lower_pattern(q),
                    (false, true) => q.to_lowercase(),
                    _ => q.to_string(),
                };
                if regex {
                    crate::luapat::find("", &ql)?; // report a malformed pattern once, up front
                }
                let limit = u(a, "limit").unwrap_or(200);
                let ctx = u(a, "context").unwrap_or(0);
                let root = self.resolve(s(a, "root").unwrap_or("game"))?;
                let (mut out, mut total, mut scanned) = (vec![], 0usize, 0usize);
                for r in self.descendants(root) {
                    if !is_script(self.class_of(r)) {
                        continue;
                    }
                    scanned += 1;
                    let src = self.source(r);
                    let lines: Vec<&str> = src.split('\n').collect();
                    let p = self.path_of(r);
                    for (i, line) in lines.iter().enumerate() {
                        let hay = if icase { line.to_lowercase() } else { line.to_string() };
                        let hit = if regex { crate::luapat::find(&hay, &ql)?.is_some() } else { hay.contains(&ql) };
                        if !hit {
                            continue;
                        }
                        total += 1;
                        if out.len() >= limit {
                            continue;
                        }
                        let cut = |l: &str| l.chars().take(240).collect::<String>();
                        if ctx > 0 {
                            let lo = i.saturating_sub(ctx);
                            let hi = (i + ctx).min(lines.len() - 1);
                            let blk: Vec<String> = (lo..=hi)
                                .map(|j| format!("{p}:{}{} {}", j + 1, if j == i { ":" } else { "-" }, cut(lines[j])))
                                .collect();
                            out.push(json!(blk.join("\n")));
                        } else {
                            out.push(json!(format!("{p}:{}: {}", i + 1, cut(line))));
                        }
                    }
                }
                let mut r = json!({ "matches": out, "total": total, "scanned": scanned });
                if total > limit {
                    r["truncated"] = json!(true);
                }
                Ok(r)
            }
            "undo" => {
                let steps = u(a, "steps").unwrap_or(1);
                let redo = a.get("redo").and_then(Value::as_bool).unwrap_or(false);
                let mut done = 0;
                for _ in 0..steps {
                    let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
                    let Some(snap) = from.pop() else { break };
                    to.push(snapshot(&self.dom)?);
                    self.set_dom(restore(&snap)?);
                    done += 1;
                }
                self.dirty = true;
                Ok(json!({ "done": done, "redo": redo }))
            }
            "logs" => Ok(json!({ "next": 0, "lines": [], "note": "headless place file: there is no output log" })),
            "selection" => Ok(json!([])),
            "exec" => Err("exec needs a running engine: open the place in Studio (place action launch), or use the typed tools on the file".into()),
            "batch" => {
                let ops = a.get("ops").and_then(Value::as_array).ok_or("ops required")?.clone();
                let atomic = a.get("atomic").and_then(Value::as_bool).unwrap_or(true);
                let snap = snapshot(&self.dom)?;
                let (undo_len, redo) = (self.undo.len(), std::mem::take(&mut self.redo));
                let mut results = vec![];
                for (i, o) in ops.iter().enumerate() {
                    let name = s(o, "op").unwrap_or("");
                    let args = o.get("args").cloned().unwrap_or_else(|| json!({}));
                    let r = if name == "batch" { Err("nested batch".to_string()) } else { self.op(name, &args) };
                    match r {
                        Ok(v) => results.push(v),
                        Err(e) if atomic => {
                            self.set_dom(restore(&snap)?);
                            self.undo.truncate(undo_len);
                            self.redo = redo;
                            return Ok(json!({ "ok": false, "failed": i + 1, "error": e, "rolledBack": true, "completed": i }));
                        }
                        Err(e) => results.push(json!({ "error": e })),
                    }
                }
                // the whole batch is one undo step
                self.undo.truncate(undo_len);
                self.push_undo(snap);
                Ok(json!({ "ok": true, "results": results }))
            }
            other => Err(format!("unknown op '{other}'")),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared state used by the tools
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Headless {
    doc: Mutex<Option<Doc>>,
}

impl Headless {
    pub fn is_open(&self) -> bool {
        self.doc.lock().unwrap().is_some()
    }

    pub fn call(&self, op: &str, args: &Value) -> R<Value> {
        let mut g = self.doc.lock().unwrap();
        let doc = g.as_mut().ok_or("no place file is open headless: use place action open or new")?;
        doc.op(op, args)
    }

    pub fn status(&self) -> Value {
        self.doc.lock().unwrap().as_ref().map(Doc::summary).unwrap_or(Value::Null)
    }

    pub fn open(&self, path: &Path, force: bool) -> R<Value> {
        let mut g = self.doc.lock().unwrap();
        if let Some(d) = g.as_ref() {
            if d.dirty && !force {
                return Err(format!("{} has unsaved changes: save it, or pass force", d.path.display()));
            }
        }
        let t = std::time::Instant::now();
        let d = Doc::open(path)?;
        let mut s = d.summary();
        s["loadMs"] = json!(t.elapsed().as_millis() as u64);
        if studio_lock(path) {
            s["warning"] = json!("Studio has this file open: edits here would conflict with Studio's copy; save refuses unless force");
        }
        *g = Some(d);
        Ok(s)
    }

    pub fn new_place(&self, path: &Path, force: bool) -> R<Value> {
        let mut g = self.doc.lock().unwrap();
        if let Some(d) = g.as_ref() {
            if d.dirty && !force {
                return Err(format!("{} has unsaved changes: save it, or pass force", d.path.display()));
            }
        }
        if path.exists() && !force {
            return Err(format!("{} exists: open it, or pass force to replace it", path.display()));
        }
        let d = Doc::new_place(path)?;
        let s = d.summary();
        *g = Some(d);
        Ok(s)
    }

    pub fn save(&self, to: Option<&Path>, force: bool) -> R<Value> {
        let mut g = self.doc.lock().unwrap();
        let d = g.as_mut().ok_or("no place file is open")?;
        let p = d.save(to, force)?;
        Ok(json!({ "saved": p.to_string_lossy(), "format": if d.binary { "binary" } else { "xml" } }))
    }

    pub fn close(&self, force: bool) -> R<Value> {
        let mut g = self.doc.lock().unwrap();
        if let Some(d) = g.as_ref() {
            if d.dirty && !force {
                return Err(format!("{} has unsaved changes: save it, or pass force", d.path.display()));
            }
        }
        Ok(json!({ "closed": g.take().map(|d| d.path.to_string_lossy().into_owned()) }))
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.doc.lock().unwrap().as_ref().map(|d| d.path.clone())
    }

    pub fn dirty(&self) -> bool {
        self.doc.lock().unwrap().as_ref().is_some_and(|d| d.dirty)
    }

    /// Write the open place to `path` (a copy: the document keeps its own path).
    pub fn export_to(&self, path: &Path) -> R<()> {
        let g = self.doc.lock().unwrap();
        let d = g.as_ref().ok_or("no place file is open")?;
        let binary = is_binary_path(path)?;
        let f = fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let w = BufWriter::new(f);
        let refs = d.dom.root().children().to_vec();
        if binary {
            rbx_binary::to_writer(w, &d.dom, &refs).map_err(|e| e.to_string())
        } else {
            rbx_xml::to_writer_default(w, &d.dom, &refs).map_err(|e| e.to_string())
        }
    }

    /// Replace the open place with the one in `path`, as one undo step.
    pub fn import_from(&self, path: &Path) -> R<Value> {
        let mut g = self.doc.lock().unwrap();
        let d = g.as_mut().ok_or("no place file is open")?;
        let f = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let dom = if is_binary_path(path)? {
            rbx_binary::from_reader(BufReader::new(f)).map_err(|e| e.to_string())?
        } else {
            rbx_xml::from_reader_default(BufReader::new(f)).map_err(|e| e.to_string())?
        };
        let snap = snapshot(&d.dom)?;
        d.push_undo(snap);
        d.redo.clear();
        d.set_dom(dom);
        d.dirty = true;
        Ok(d.summary())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rrmcp-test-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    fn doc() -> Doc {
        Doc::new_place(&tmp("t.rbxl")).unwrap()
    }

    fn ok(d: &mut Doc, op: &str, a: Value) -> Value {
        d.op(op, &a).unwrap_or_else(|e| panic!("{op} {a}: {e}"))
    }

    #[test]
    fn orientation_round_trip() {
        for deg in [[0.0, 45.0, 0.0], [30.0, -60.0, 15.0], [-89.0, 10.0, 170.0]] {
            let back = to_orientation(&from_orientation(deg));
            for i in 0..3 {
                assert!((back[i] - deg[i]).abs() < 1e-6, "{deg:?} -> {back:?}");
            }
        }
    }

    #[test]
    fn create_set_save_reopen_binary_and_xml() {
        let mut d = doc();
        ok(&mut d, "create", json!({ "class": "Model", "name": "Tower", "props": { "Pivot": { "pos": [0, 10, 0], "rot": [0, 45, 0] } },
            "children": [{ "class": "Part", "name": "Base", "props": { "Size": [10, 2, 10], "Anchored": true, "BrickColor": "Bright red", "Material": "Slate" } }] }));
        ok(&mut d, "set", json!({ "path": "Workspace.Tower", "props": { "@Level": 3, "$tags": ["Building"] } }));
        ok(&mut d, "script_write", json!({ "path": "ServerScriptService.A.B", "class": "Script", "source": "print(1)" }));
        for ext in ["rbxl", "rbxlx"] {
            let p = tmp(&format!("round.{ext}"));
            d.save(Some(&p), true).unwrap();
            let mut e = Doc::open(&p).unwrap();
            let base = ok(&mut e, "get", json!({ "path": "Workspace.Tower.Base", "props": ["Position", "Orientation", "Size", "Color", "Material", "Anchored"] }));
            assert_eq!(base["props"]["Color"], json!("#c4281c"), "{ext}: BrickColor migrates to Color");
            assert_eq!(base["props"]["Material"], json!("Slate"));
            assert_eq!(base["props"]["Orientation"], json!([0, 45, 0]));
            assert_eq!(base["props"]["Size"], json!([10, 2, 10]));
            let t = ok(&mut e, "get", json!({ "path": "Workspace.Tower" }));
            assert_eq!(t["attrs"]["Level"], json!(3));
            assert_eq!(t["tags"], json!(["Building"]));
            let src = ok(&mut e, "script_read", json!({ "path": "ServerScriptService.A.B" }));
            assert_eq!(src["text"], json!("1\tprint(1)"));
        }
    }

    #[test]
    fn transactions_batch_and_undo() {
        let mut d = doc();
        let r = ok(&mut d, "batch", json!({ "ops": [
            { "op": "create", "args": { "class": "Part", "name": "B1" } },
            { "op": "set", "args": { "path": "Workspace.Nope", "props": { "Anchored": true } } } ] }));
        assert_eq!(r["ok"], json!(false));
        assert_eq!(r["failed"], json!(2));
        assert!(d.resolve("Workspace.B1").is_err(), "rolled back");
        assert!(d.op("set", &json!({ "path": "Workspace.Baseplate", "props": { "Material": "Bogus" } })).is_err());
        ok(&mut d, "create", json!({ "class": "Part", "name": "U" }));
        ok(&mut d, "delete", json!({ "path": "Workspace.U" }));
        assert!(d.resolve("Workspace.U").is_err());
        ok(&mut d, "undo", json!({}));
        assert!(d.resolve("Workspace.U").is_ok());
    }

    #[test]
    fn duplicate_and_case_paths() {
        let mut d = doc();
        ok(&mut d, "create", json!({ "items": [{ "class": "Part", "name": "Wall" }, { "class": "Part", "name": "Wall" }, { "class": "Part", "name": "wall" }, { "class": "Folder", "name": "Stuff" }] }));
        let r = ok(&mut d, "create", json!({ "class": "Part", "name": "Wall" }));
        assert_eq!(r["created"], json!(["Workspace.Wall#3"]));
        ok(&mut d, "set", json!({ "path": "Workspace.Wall#2", "props": { "Position": [5, 5, 5] } }));
        let g = ok(&mut d, "get", json!({ "path": "Workspace.Wall#2", "props": ["Position"] }));
        assert_eq!(g["props"]["Position"], json!([5, 5, 5]));
        let first = ok(&mut d, "get", json!({ "path": "Workspace.Wall", "props": ["Position"] }));
        assert_eq!(first["props"]["Position"], json!([0, 0, 0]));
        assert!(d.op("get", &json!({ "path": "Workspace.WALL" })).unwrap_err().contains("by case only"));
        assert!(d.op("get", &json!({ "path": "Workspace.stuff" })).is_ok());        let r = ok(&mut d, "delete", json!({ "paths": ["Workspace.Wall", "Workspace.Wall#2"] }));
        assert_eq!(r["removed"], json!(["Workspace.Wall", "Workspace.Wall#2"]));
    }

    #[test]
    fn scale_and_grep_patterns() {
        let mut d = doc();
        ok(&mut d, "create", json!({ "class": "Model", "name": "M", "children": [
            { "class": "Part", "name": "A", "props": { "Size": [2, 2, 2], "Position": [0, 1, 0] } },
            { "class": "Part", "name": "B", "props": { "Size": [2, 2, 2], "Position": [0, 5, 0] } } ] }));
        ok(&mut d, "set", json!({ "path": "Workspace.M", "props": { "Scale": 2 } }));
        let g = ok(&mut d, "get", json!({ "paths": ["Workspace.M.A", "Workspace.M.B"], "props": ["Position", "Size"] }));
        // pivot is the bounding-box centre (y = 3): A 1 -> -1, B 5 -> 7
        assert_eq!(g[0]["props"]["Position"], json!([0, -1, 0]));
        assert_eq!(g[1]["props"]["Position"], json!([0, 7, 0]));
        assert_eq!(g[1]["props"]["Size"], json!([4, 4, 4]));
        ok(&mut d, "script_write", json!({ "path": "ServerScriptService.S", "class": "Script", "source": "local DAMAGE = 25\nlocal speed = 10" }));
        let m = ok(&mut d, "grep", json!({ "query": "%u+ = %d+", "regex": true }));
        assert_eq!(m["total"], json!(1));
        let m = ok(&mut d, "grep", json!({ "query": "%a+ = %d+", "regex": true }));
        assert_eq!(m["total"], json!(2));
        let m = ok(&mut d, "grep", json!({ "query": "SPEED", "ignoreCase": true }));
        assert_eq!(m["total"], json!(1));
    }

    #[test]
    fn save_refuses_studio_lock_and_outside_changes() {
        let p = tmp("locked.rbxl");
        let mut d = Doc::new_place(&p).unwrap();
        d.save(None, true).unwrap();
        let mut lock = p.as_os_str().to_owned();
        lock.push(".lock");
        fs::write(&lock, "x").unwrap();
        assert!(d.save(None, false).unwrap_err().contains("open in Studio"));
        fs::remove_file(&lock).unwrap();
        d.save(None, false).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&p, b"changed elsewhere").unwrap();
        assert!(d.save(None, false).unwrap_err().contains("changed on disk"));
        d.save(None, true).unwrap();
    }
}
