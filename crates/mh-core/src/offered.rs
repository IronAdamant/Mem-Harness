//! The tools each backend server listed, kept for the hooks.
//!
//! A backend hides a whole group of tools when its `*_DISABLE` list names
//! the group, and only the server knows which tools a group holds. The
//! hooks hold no MCP connection, so without this a hint could name a tool
//! switched off through its group. The MCP server writes, after each
//! successful `tools/list` of a backend, `<harness>/tools/<backend>.json`:
//! the exposed names the server listed and the disable list it was started
//! with. A hook trusts the file only while the config's disable list for
//! that backend is the same; otherwise (or with no file yet) it knows only
//! the names disabled one by one.

use mh_json::Value;
use std::path::{Path, PathBuf};

/// The folder of the saved lists inside a harness folder.
pub fn dir(harness: &Path) -> PathBuf {
    harness.join("tools")
}

fn file(harness: &Path, backend: &str) -> Option<PathBuf> {
    let ok = !backend.is_empty()
        && backend
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
    ok.then(|| dir(harness).join(format!("{backend}.json")))
}

/// Keep what `backend` listed (`exposed` names) under the disable list
/// `disabled` it was started with. Written in place: a half-written file
/// does not parse and is read as no list.
pub fn save(
    harness: &Path,
    backend: &str,
    disabled: &[String],
    exposed: &[String],
) -> Result<(), String> {
    let Some(path) = file(harness, backend) else {
        return Err(format!("{backend:?} is not a backend name"));
    };
    let list = |l: &[String]| Value::Array(l.iter().cloned().map(Value::str).collect());
    let v = Value::obj(vec![("disabled", list(disabled)), ("tools", list(exposed))]);
    std::fs::create_dir_all(dir(harness))
        .and_then(|_| std::fs::write(&path, v.to_json() + "\n"))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The exposed names `backend` listed, when the saved list was made under
/// the same disable list as `disabled` (compared without case or order).
pub fn load(harness: &Path, backend: &str, disabled: &[String]) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(file(harness, backend)?).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    let strings = |k: &str| -> Option<Vec<String>> {
        v.get(k)?
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    let norm = |l: &[String]| {
        let mut l: Vec<String> = l.iter().map(|s| s.to_lowercase()).collect();
        l.sort();
        l.dedup();
        l
    };
    if norm(&strings("disabled")?) != norm(disabled) {
        return None;
    }
    strings("tools")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_trusted_only_under_the_same_disable_list() {
        let h = std::env::temp_dir().join(format!("mh-offered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        let s = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(load(&h, "stele", &[]).is_none());
        save(
            &h,
            "stele",
            &s(&["notes", "kv"]),
            &s(&["stele_find_references"]),
        )
        .unwrap();
        assert_eq!(
            load(&h, "stele", &s(&["KV", "notes"])).unwrap(),
            ["stele_find_references"]
        );
        assert!(load(&h, "stele", &s(&["notes"])).is_none());
        std::fs::write(dir(&h).join("stele.json"), "{\"disabled\":[").unwrap();
        assert!(load(&h, "stele", &s(&["notes", "kv"])).is_none());
        assert!(save(&h, "../x", &[], &[]).is_err());
        let _ = std::fs::remove_dir_all(&h);
    }
}
