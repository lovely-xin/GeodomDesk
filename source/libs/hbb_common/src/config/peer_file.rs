//! Peer profiles share one filename convention across imports and local storage.
use sodiumoxide::base64;
use std::path::PathBuf;

fn needs_encoding(id: &str) -> bool {
    id.bytes().any(|b| br#"<>:/\|?*"#.contains(&b))
}

/// Older profiles use base64 only for IDs that contain filename separators.
/// The prefix itself is also legal in a registered ID.
pub fn id_from_file_stem(stem: &str) -> Option<String> {
    if let Some(encoded) = stem.strip_prefix("id~") {
        let id = String::from_utf8(sodiumoxide::hex::decode(encoded).ok()?).ok()?;
        return (!id.is_empty()).then_some(id);
    }
    if let Some(encoded) = stem.strip_prefix("base64_") {
        if let Some(id) = base64::decode(encoded, base64::Variant::Original)
            .ok()
            .and_then(|raw| String::from_utf8(raw).ok())
            .filter(|id| needs_encoding(id))
        {
            return Some(id);
        }
    }
    (!stem.is_empty()).then(|| stem.to_owned())
}

pub(super) fn path(directory: PathBuf, id: &str) -> PathBuf {
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
        return directory.join(format!("{id}.toml"));
    }
    let stem = if needs_encoding(id) {
        format!("base64_{}", base64::encode(id, base64::Variant::Original))
    } else {
        id.to_owned()
    };
    // Keep the original filename unless it is ambiguous or already belongs
    // to a differently cased ID on this volume. Remember that choice even if
    // the other device is subsequently removed.
    let escaped = directory.join(format!("id~{}.toml", sodiumoxide::hex::encode(id)));
    if stem.contains('/')
        || matches!(id, "" | "." | "..")
        || stem.starts_with("id~")
        || id_from_file_stem(&stem).as_deref() != Some(id)
        || escaped.exists()
    {
        return escaped;
    }
    let file_name = format!("{stem}.toml");
    let legacy = directory.join(&file_name);
    if legacy.exists()
        && !directory.read_dir().is_ok_and(|mut entries| {
            entries.any(|e| e.is_ok_and(|e| e.file_name() == file_name.as_str()))
        })
    {
        return escaped;
    }
    legacy
}
