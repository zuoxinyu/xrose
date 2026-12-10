use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::core::logs::redact::{LogRedactor, RedactionRules};
use crate::core::logs::redact_mcp_tokens;
use crate::mesh::MeshProfile;
use crate::model::AppModel;
use crate::paths::AppPaths;
use crate::privacy;
use crate::subscription::Subscription;
use crate::util::sha256_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailVisibility {
    Masked,
    Detailed,
}

impl DetailVisibility {
    pub fn from_grant_and_settings(has_details_scope: bool, privacy_mode: bool) -> Self {
        if has_details_scope && !privacy_mode {
            Self::Detailed
        } else {
            Self::Masked
        }
    }

    pub fn is_privacy_suppressed(has_details_scope: bool, privacy_mode: bool) -> bool {
        has_details_scope && privacy_mode
    }

    pub fn is_masked(self) -> bool {
        self == Self::Masked
    }
}

pub fn format_rfc3339_utc(unix_secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(unix_secs, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".into())
}

/// Strips ASCII control chars and Unicode bidi/zero-width overrides from
/// untrusted strings (node names, rule names, log lines) before returning to MCP.
pub fn sanitize_untrusted(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(max_chars));
    let mut count = 0usize;
    let mut last_space = false;
    for ch in raw.chars() {
        let filtered = if is_forbidden_bidi_or_zero_width(ch) {
            continue;
        } else if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') {
                ' '
            } else {
                continue;
            }
        } else {
            ch
        };
        if filtered == ' ' {
            if last_space || count == 0 {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if count >= max_chars {
            let trimmed = cleaned.trim_end().to_string();
            return format!("{trimmed}…");
        }
        cleaned.push(filtered);
        count += 1;
    }
    cleaned.trim_end().to_string()
}

fn is_forbidden_bidi_or_zero_width(ch: char) -> bool {
    matches!(
        ch,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
    )
}

/// Derives a grant-scoped opaque identifier matching `^[A-Za-z0-9_-]{1,128}$`.
pub fn derive_opaque_id(grant_salt: &str, kind: &str, raw: &str) -> String {
    let digest = sha256_bytes(format!("{grant_salt}:{kind}:{raw}").as_bytes());
    let clean_kind: String = kind
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    let prefix = if clean_kind.is_empty() {
        "obj"
    } else {
        clean_kind.as_str()
    };
    format!("{prefix}_{}", &digest[..16])
}

pub(crate) fn build_redactor(
    model: &AppModel,
    subs: &[Subscription],
    mesh_profiles: &[MeshProfile],
    paths: &AppPaths,
) -> Option<LogRedactor> {
    let mut rules = RedactionRules::default();
    if model.dns.fake_ip {
        rules.fake_ip = model.dns.fake_ip_range.parse().ok();
    }
    for node in &model.nodes {
        rules.node(node);
    }
    for sub in subs {
        rules.subscription(sub);
    }
    for mesh in mesh_profiles {
        rules.mesh_profile(mesh);
    }
    rules.path(&paths.config_dir, "$XROSE_CONFIG");
    rules.path(&paths.data_dir, "$XROSE_DATA");
    rules.path(&paths.cache_dir, "$XROSE_CACHE");
    rules.path(&paths.runtime_dir, "$XROSE_RUNTIME");
    if let Ok(key) = std::fs::read_to_string(paths.secrets_key()) {
        for line in key.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                rules.secret(trimmed);
            }
        }
    }
    rules.build().ok()
}

pub(crate) fn redact_text(redactor: Option<&LogRedactor>, text: &str) -> String {
    let pass1 = match redactor {
        Some(r) => r.message(text).into_owned(),
        None => text.to_string(),
    };
    redact_mcp_tokens(&pass1)
}

pub(crate) fn redact_value_strings(redactor: Option<&LogRedactor>, value: &mut Value) {
    match value {
        Value::String(s) => {
            *s = redact_text(redactor, s);
        }
        Value::Array(items) => {
            for item in items {
                redact_value_strings(redactor, item);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                redact_value_strings(redactor, val);
            }
        }
        _ => {}
    }
}

pub fn mask_server_host(server: &str, visibility: DetailVisibility) -> String {
    if visibility == DetailVisibility::Detailed {
        return server.to_string();
    }
    let clean = server.trim();
    if let Ok(ip) = clean.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        return privacy::mask_ip(ip);
    }
    privacy::mask_magic_dns_suffix(clean)
}
