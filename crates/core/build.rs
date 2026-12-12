use std::collections::BTreeMap;
use std::path::PathBuf;

const KEY_VARS: &[&str] = &[
    "HEPHZIBAH_YOUVERSION_API_KEY",
    "HEPHZIBAH_ESV_API_KEY",
    "HEPHZIBAH_NLT_API_KEY",
    "HEPHZIBAH_API_BIBLE_KEY",
];

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let env_file = manifest_dir.join("../../.env.keys");
    println!("cargo:rerun-if-changed={}", env_file.display());

    let file_values = parse_env_file(&env_file);
    for &var in KEY_VARS {
        println!("cargo:rerun-if-env-changed={var}");
        let val = std::env::var(var)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| file_values.get(var).cloned().filter(|s| !s.is_empty()));
        if let Some(v) = val {
            println!("cargo:rustc-env={var}={v}");
        }
    }
}

fn parse_env_file(path: &PathBuf) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let mut val = v.trim();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = &val[1..val.len() - 1];
        }
        if !key.is_empty() && !val.is_empty() {
            map.insert(key.to_string(), val.trim().to_string());
        }
    }
    map
}
