use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::plan::ArrayMode;

/// Recursively merge `patch` into `target`.
///
/// Objects merge key-by-key; arrays either replace or append unique elements;
/// scalars replace. Returns whether anything changed.
pub fn merge(target: &mut Value, patch: &Value, array_mode: ArrayMode) -> bool {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            let mut changed = false;
            for (key, value) in patch {
                match target.get_mut(key) {
                    Some(existing) => changed |= merge(existing, value, array_mode),
                    None => {
                        target.insert(key.clone(), value.clone());
                        changed = true;
                    }
                }
            }
            changed
        }
        (Value::Array(target), Value::Array(patch)) => match array_mode {
            ArrayMode::Replace => {
                if target == patch {
                    false
                } else {
                    *target = patch.clone();
                    true
                }
            }
            ArrayMode::AppendUnique => {
                let mut changed = false;
                for item in patch {
                    if !target.contains(item) {
                        target.push(item.clone());
                        changed = true;
                    }
                }
                changed
            }
        },
        (target, patch) => {
            if *target == *patch {
                false
            } else {
                *target = patch.clone();
                true
            }
        }
    }
}

/// Read a JSON object from disk. A missing or empty file becomes `{}`.
/// Existing malformed JSON is an error: never overwrite a user config we
/// could not understand.
pub fn read_or_empty(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Value::Object(Default::default())),
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("cannot parse {} as JSON", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(Value::Object(Default::default()))
        }
        Err(err) => Err(err).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Write pretty JSON, backing up an existing file first.
pub fn write_with_backup(path: &Path, value: &Value) -> Result<Option<PathBuf>> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }

    let backup = if path.exists() {
        Some(super::apply::backup_file(path)?)
    } else {
        None
    };

    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(backup)
}

/// Reject a non-object root rather than replacing a config shape we do not own.
pub fn ensure_object(value: &Value, path: &Path) -> Result<()> {
    if value.is_object() {
        Ok(())
    } else {
        bail!("{} does not contain a JSON object", path.display())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn merge_preserves_unknown_keys_and_is_idempotent() {
        let mut target = json!({
            "mcpServers": {
                "other": { "command": "other-server" }
            },
            "theme": "dark"
        });
        let patch = json!({
            "mcpServers": {
                "memvault": {
                    "command": "memvault-mcp",
                    "args": ["--transport", "stdio"]
                }
            }
        });

        assert!(merge(&mut target, &patch, ArrayMode::Replace));
        assert_eq!(target["theme"], "dark");
        assert_eq!(target["mcpServers"]["other"]["command"], "other-server");
        assert_eq!(target["mcpServers"]["memvault"]["command"], "memvault-mcp");
        assert!(!merge(&mut target, &patch, ArrayMode::Replace));
    }

    #[test]
    fn append_unique_does_not_duplicate_plugin_entries() {
        let mut target = json!({ "plugin": ["/old/plugin.mjs"] });
        let patch = json!({ "plugin": ["/new/plugin.mjs"] });

        assert!(merge(&mut target, &patch, ArrayMode::AppendUnique));
        assert_eq!(
            target["plugin"],
            json!(["/old/plugin.mjs", "/new/plugin.mjs"])
        );
        assert!(!merge(&mut target, &patch, ArrayMode::AppendUnique));
    }

    #[test]
    fn malformed_json_is_not_silently_replaced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{not json").expect("write");
        let err = read_or_empty(&path).expect_err("malformed JSON must fail");
        assert!(err.to_string().contains("cannot parse"));
    }

    #[test]
    fn missing_and_empty_files_become_objects() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.json");
        let empty = dir.path().join("empty.json");
        std::fs::write(&empty, "  \n").expect("write");
        assert!(read_or_empty(&missing).expect("missing").is_object());
        assert!(read_or_empty(&empty).expect("empty").is_object());
    }

    #[test]
    fn ensure_object_rejects_scalars() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.json");
        let err = ensure_object(&json!(["not", "an", "object"]), &path)
            .expect_err("arrays are not config objects");
        assert!(err.to_string().contains("does not contain a JSON object"));
    }
}
