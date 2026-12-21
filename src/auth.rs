//! The shared secret between this server, its relays and the Studio plugin.
//!
//! Generated once per user and kept in the user's data folder; `install`
//! writes it into the plugin. Every bridge request must carry it, so other
//! programs on the machine cannot drive Studio through the bridge.

use std::env;
use std::fs;
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    if let Some(l) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(l).join("rust-roblox-mcp");
    }
    if let Some(h) = env::var_os("HOME") {
        return PathBuf::from(h).join(".rust-roblox-mcp");
    }
    env::temp_dir().join("rust-roblox-mcp")
}

pub fn token_path() -> PathBuf {
    data_dir().join("token")
}

fn fresh() -> String {
    // std seeds every RandomState from the OS's secure random source; SipHash
    // output under unknown keys is unpredictable, which is all a local token needs.
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for i in 0..3u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// The token, created on first use. RRMCP_TOKEN overrides it.
pub fn token() -> String {
    if let Ok(t) = env::var("RRMCP_TOKEN") {
        if !t.trim().is_empty() {
            return t.trim().to_string();
        }
    }
    let p = token_path();
    if let Ok(t) = fs::read_to_string(&p) {
        let t = t.trim();
        if t.len() >= 16 {
            return t.to_string();
        }
    }
    let t = fresh();
    let _ = fs::create_dir_all(data_dir());
    let _ = fs::write(&p, &t);
    t
}
