//! Per-user, project-scoped incremental file cache (stored outside the repository checkout).

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::lint::{Diagnostic, SuppressionRecord};

use super::{
    discovery::{canonicalize_dir, strip_prefix_aware},
    hash::{sha256_hex, sha256_prefix16},
};

const CACHE_SCHEMA_VERSION: usize = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedFileRecord {
    pub(crate) content_hash: String,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) suppressions: Vec<SuppressionRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachePayload {
    schema_version: usize,
    binary_version: String,
    config_hash: String,
    files: BTreeMap<String, CachedFileRecord>,
}

#[derive(Debug)]
pub(crate) struct FileCache {
    cache_file: Option<PathBuf>,
    binary_version: String,
    config_hash: String,
    entries: BTreeMap<String, CachedFileRecord>,
    dirty: bool,
}

impl FileCache {
    pub(crate) fn disabled() -> Self {
        Self {
            cache_file: None,
            binary_version: String::new(),
            config_hash: String::new(),
            entries: BTreeMap::new(),
            dirty: false,
        }
    }

    pub(crate) fn load(project_root: &Path, binary_version: &str, config_hash: &str) -> Self {
        let Some(cache_file) = resolve_cache_file(project_root) else {
            return Self::disabled();
        };
        let binary_stamp = executable_stamp(binary_version);

        let mut cache = Self {
            cache_file: Some(cache_file.clone()),
            binary_version: binary_stamp.clone(),
            config_hash: config_hash.to_string(),
            entries: BTreeMap::new(),
            dirty: false,
        };

        let Ok(raw) = fs::read_to_string(&cache_file) else {
            return cache;
        };
        if let Ok(payload) = serde_json::from_str::<CachePayload>(&raw)
            && payload.schema_version == CACHE_SCHEMA_VERSION
            && payload.binary_version == binary_stamp
            && payload.config_hash == config_hash
        {
            cache.entries = payload.files;
        } else {
            cache.dirty = true;
        }
        cache
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.cache_file.is_some()
    }

    pub(crate) fn lookup(&self, repo_rel: &str, content_hash: &str) -> Option<&CachedFileRecord> {
        let entry = self.entries.get(repo_rel)?;
        (entry.content_hash == content_hash).then_some(entry)
    }

    pub(crate) fn insert(&mut self, repo_rel: String, record: CachedFileRecord) {
        if !self.is_enabled() {
            return;
        }
        self.entries.insert(repo_rel, record);
        self.dirty = true;
    }

    pub(crate) fn save(&self) {
        if !self.dirty {
            return;
        }
        let Some(ref cache_file) = self.cache_file else {
            return;
        };
        if let Some(parent) = cache_file.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let payload = CachePayload {
            schema_version: CACHE_SCHEMA_VERSION,
            binary_version: self.binary_version.clone(),
            config_hash: self.config_hash.clone(),
            files: self.entries.clone(),
        };
        let Ok(serialized) = serde_json::to_string(&payload) else {
            return;
        };
        let tmp_path = cache_file.with_extension(format!("tmp.{}", std::process::id()));
        if fs::write(&tmp_path, serialized).is_ok() && fs::rename(&tmp_path, cache_file).is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
    }
}

pub(crate) fn compute_config_hash(
    binary_version: &str,
    fingerprint_inputs: &[(String, String)],
    only_rules: &[String],
    ignore_rules: &[String],
) -> String {
    let mut buf = Vec::new();
    buf.extend_from_slice(binary_version.as_bytes());
    buf.push(0);
    for (label, content) in fingerprint_inputs {
        buf.extend_from_slice(label.as_bytes());
        buf.push(0);
        buf.extend_from_slice(content.as_bytes());
        buf.push(0);
    }
    buf.extend_from_slice(b"--only:");
    for r in only_rules {
        buf.extend_from_slice(r.as_bytes());
        buf.push(b',');
    }
    buf.push(0);
    buf.extend_from_slice(b"--ignore:");
    for r in ignore_rules {
        buf.extend_from_slice(r.as_bytes());
        buf.push(b',');
    }
    sha256_hex(&buf)
}

pub(crate) fn hash_file_content(content: &str) -> String {
    sha256_prefix16(content.as_bytes())
}

fn executable_stamp(version: &str) -> String {
    if let Ok(exe) = env::current_exe()
        && let Ok(meta) = fs::metadata(exe)
    {
        let len = meta.len();
        let nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        return format!("{version}:{len}:{nanos}");
    }
    version.to_string()
}

fn resolve_cache_file(project_root: &Path) -> Option<PathBuf> {
    let cache_root = resolve_cache_root()?;
    let canon_root = canonicalize_dir(project_root);

    let canon_cache = canonicalize_dir(&cache_root);
    if strip_prefix_aware(&canon_root, &canon_cache).is_some() {
        return None;
    }

    let project_key = sha256_prefix16(canon_root.to_string_lossy().as_bytes());
    Some(cache_root.join(project_key).join("cache-v2.json"))
}

fn resolve_cache_root() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("SLOPLINT_CACHE_DIR")
        && !explicit.is_empty()
    {
        return Some(PathBuf::from(explicit));
    }
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            return Some(p.join("sloplint"));
        }
    }
    dirs::cache_dir().map(|d| d.join("sloplint"))
}
