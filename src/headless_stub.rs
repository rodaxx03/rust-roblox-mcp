//! Built without the `headless` feature: place files need Studio.

use serde_json::Value;
use std::path::{Path, PathBuf};

const OFF: &str = "this build has no headless support (built without the `headless` feature)";

#[derive(Default)]
pub struct Headless;

impl Headless {
    pub fn is_open(&self) -> bool { false }
    pub fn call(&self, _op: &str, _args: &Value) -> Result<Value, String> { Err(OFF.into()) }
    pub fn status(&self) -> Value { Value::Null }
    pub fn open(&self, _p: &Path, _force: bool) -> Result<Value, String> { Err(OFF.into()) }
    pub fn new_place(&self, _p: &Path, _force: bool) -> Result<Value, String> { Err(OFF.into()) }
    pub fn save(&self, _to: Option<&Path>, _force: bool) -> Result<Value, String> { Err(OFF.into()) }
    pub fn close(&self, _force: bool) -> Result<Value, String> { Err(OFF.into()) }
    pub fn path(&self) -> Option<PathBuf> { None }
    pub fn dirty(&self) -> bool { false }
    pub fn export_to(&self, _p: &Path) -> Result<(), String> { Err(OFF.into()) }
    pub fn import_from(&self, _p: &Path) -> Result<Value, String> { Err(OFF.into()) }
}
