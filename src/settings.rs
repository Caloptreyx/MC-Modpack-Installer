use crate::providers::Provider;
use shared::extensions::settings::{
    ExtensionSettings, SettingsDeserializeExt, SettingsDeserializer, SettingsSerializeExt,
    SettingsSerializer,
};

pub const DEFAULT_INSTALLER_IMAGE: &str = "python:3.13-slim";

/// Normalizes a project reference (`modrinth:<id-or-slug>` or `curseforge:<id>`) to lowercase,
/// returning `None` if it is malformed.
pub fn normalize_project_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (prefix, rest) = trimmed.split_once(':')?;
    let provider = prefix.trim().to_ascii_lowercase();
    let identifier = rest.trim().to_ascii_lowercase();
    if identifier.is_empty() || identifier.len() > 100 {
        return None;
    }
    match provider.as_str() {
        "modrinth" => {
            if identifier
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
            {
                Some(format!("modrinth:{identifier}"))
            } else {
                None
            }
        }
        "curseforge" => {
            if identifier.bytes().all(|b| b.is_ascii_digit()) && identifier.parse::<u64>().is_ok() {
                Some(format!("curseforge:{identifier}"))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Normalizes and deduplicates a list of project references, returning the first invalid entry on error.
pub fn normalize_project_refs<'a, I>(entries: I) -> Result<Vec<String>, String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut normalized = Vec::new();
    for entry in entries {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(clean) = normalize_project_ref(trimmed) else {
            return Err(trimmed.to_string());
        };
        if !normalized.contains(&clean) {
            normalized.push(clean);
        }
    }
    Ok(normalized)
}

#[derive(Clone)]
pub struct ExtensionSettingsData {
    pub security: crate::security::SecurityPolicy,
    /// Whether modpacks can be browsed and installed from Modrinth.
    pub modrinth_enabled: bool,
    /// Whether modpacks can be browsed and installed from CurseForge (requires an API key).
    pub curseforge_enabled: bool,
    /// CurseForge Core API key, stored encrypted and never sent to clients.
    pub curseforge_api_key: Option<String>,
    /// Whether users may wipe all server files when installing a modpack.
    pub allow_clean_install: bool,
    /// Docker image the installation script runs in. Needs `python3` (3.12+) and glibc.
    pub installer_image: String,
    /// Additional client-only mods removed after installing, as mod ids or
    /// case-insensitive filename globs (e.g. `oculus`, `*-client-*.jar`).
    pub excluded_mods: Vec<String>,
    /// Modpacks blocked from installation (`modrinth:<id-or-slug>` or `curseforge:<id>`).
    pub blocked_projects: Vec<String>,
    /// Modpacks highlighted in the Recommended strip (`modrinth:<id-or-slug>` or `curseforge:<id>`).
    pub recommended_projects: Vec<String>,
}

impl Default for ExtensionSettingsData {
    fn default() -> Self {
        Self {
            security: Default::default(),
            modrinth_enabled: true,
            curseforge_enabled: true,
            curseforge_api_key: None,
            allow_clean_install: true,
            installer_image: DEFAULT_INSTALLER_IMAGE.to_string(),
            excluded_mods: Vec::new(),
            blocked_projects: Vec::new(),
            recommended_projects: Vec::new(),
        }
    }
}

impl ExtensionSettingsData {
    /// The CurseForge API key when CurseForge is enabled and configured.
    pub fn curseforge_key(&self) -> Option<&str> {
        self.curseforge_api_key
            .as_deref()
            .filter(|key| self.curseforge_enabled && !key.is_empty())
    }

    /// Whether a project (identified by provider, id, and optional slug) is blocked by policy.
    pub fn is_project_blocked(&self, provider: Provider, id: &str, slug: &str) -> bool {
        let prefix = provider.as_str();
        let id_ref = format!("{prefix}:{}", id.trim().to_ascii_lowercase());
        let slug_trimmed = slug.trim();
        let slug_ref = (!slug_trimmed.is_empty())
            .then(|| format!("{prefix}:{}", slug_trimmed.to_ascii_lowercase()));

        self.blocked_projects.iter().any(|entry| {
            let Some(norm) = normalize_project_ref(entry) else {
                return false;
            };
            norm == id_ref || slug_ref.as_deref() == Some(norm.as_str())
        })
    }
}

#[async_trait::async_trait]
impl SettingsSerializeExt for ExtensionSettingsData {
    async fn serialize(
        &self,
        serializer: SettingsSerializer,
    ) -> Result<SettingsSerializer, anyhow::Error> {
        let serializer = serializer
            .write_serde_setting("security", &self.security)?
            .write_serde_setting("modrinth_enabled", &self.modrinth_enabled)?
            .write_serde_setting("curseforge_enabled", &self.curseforge_enabled)?
            .write_serde_setting("allow_clean_install", &self.allow_clean_install)?
            .write_raw_setting("installer_image", &*self.installer_image)
            .write_serde_setting("excluded_mods", &self.excluded_mods)?
            .write_serde_setting("blocked_projects", &self.blocked_projects)?
            .write_serde_setting("recommended_projects", &self.recommended_projects)?;

        Ok(
            match self
                .curseforge_api_key
                .as_deref()
                .filter(|key| !key.is_empty())
            {
                Some(key) => {
                    serializer
                        .write_raw_encrypted_setting("curseforge_api_key", key)
                        .await?
                }
                None => serializer.write_raw_setting("curseforge_api_key", ""),
            },
        )
    }
}

pub struct ExtensionSettingsDataDeserializer;

#[async_trait::async_trait]
impl SettingsDeserializeExt for ExtensionSettingsDataDeserializer {
    async fn deserialize_boxed(
        &self,
        deserializer: SettingsDeserializer<'_>,
    ) -> Result<ExtensionSettings, anyhow::Error> {
        let defaults = ExtensionSettingsData::default();

        let curseforge_api_key = match deserializer.read_raw_setting("curseforge_api_key") {
            Some(value) if !value.is_empty() => {
                match deserializer.database.decrypt_base64(value).await {
                    Ok(decrypted) => Some(decrypted.to_string()),
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "failed to decrypt stored CurseForge API key; treating CurseForge as unconfigured"
                        );
                        None
                    }
                }
            }
            _ => None,
        };

        let blocked_projects = deserializer
            .read_serde_setting::<Vec<String>>("blocked_projects")
            .unwrap_or(defaults.blocked_projects)
            .into_iter()
            .filter_map(|entry| normalize_project_ref(&entry))
            .collect();
        let recommended_projects = deserializer
            .read_serde_setting::<Vec<String>>("recommended_projects")
            .unwrap_or(defaults.recommended_projects)
            .into_iter()
            .filter_map(|entry| normalize_project_ref(&entry))
            .collect();

        Ok(Box::new(ExtensionSettingsData {
            security: deserializer
                .read_serde_setting::<crate::security::SecurityPolicy>("security")
                .ok()
                .filter(|policy| policy.is_valid())
                .unwrap_or_default(),
            modrinth_enabled: deserializer
                .read_serde_setting("modrinth_enabled")
                .unwrap_or(defaults.modrinth_enabled),
            curseforge_enabled: deserializer
                .read_serde_setting("curseforge_enabled")
                .unwrap_or(defaults.curseforge_enabled),
            curseforge_api_key,
            allow_clean_install: deserializer
                .read_serde_setting("allow_clean_install")
                .unwrap_or(defaults.allow_clean_install),
            installer_image: deserializer
                .read_raw_setting("installer_image")
                .filter(|image| !image.is_empty())
                .map(|image| image.to_string())
                .unwrap_or(defaults.installer_image),
            excluded_mods: deserializer
                .read_serde_setting("excluded_mods")
                .unwrap_or(defaults.excluded_mods),
            blocked_projects,
            recommended_projects,
        }))
    }
}

/// Loads a copy of the extension settings.
pub async fn load(state: &shared::State) -> Result<ExtensionSettingsData, anyhow::Error> {
    Ok(state
        .settings
        .get()
        .await?
        .find_extension_settings::<ExtensionSettingsData>()?
        .clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_refs_normalize_and_validate() {
        assert_eq!(
            normalize_project_ref("  Modrinth:Fabulously-Optimized "),
            Some("modrinth:fabulously-optimized".into())
        );
        assert_eq!(
            normalize_project_ref("MODRINTH:1KVo5zza"),
            Some("modrinth:1kvo5zza".into())
        );
        assert_eq!(
            normalize_project_ref("CurseForge:925200"),
            Some("curseforge:925200".into())
        );
        for bad in [
            "",
            "modrinth:",
            "curseforge:",
            "curseforge:not-a-number",
            "github:foo",
            "modrinth:bad slug",
            "modrinth:../escape",
            "upload:foo",
        ] {
            assert_eq!(
                normalize_project_ref(bad),
                None,
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn project_ref_lists_deduplicate_and_report_invalid_entries() {
        let list =
            normalize_project_refs(["Modrinth:FO", "modrinth:fo", "CurseForge:12345", "   "])
                .unwrap();
        assert_eq!(list, ["modrinth:fo", "curseforge:12345"]);

        let err = normalize_project_refs(["modrinth:ok", "curseforge:abc"]).unwrap_err();
        assert_eq!(err, "curseforge:abc");
    }

    #[test]
    fn blocked_projects_match_case_insensitively_by_id_or_slug() {
        let settings = ExtensionSettingsData {
            blocked_projects: vec![
                "Modrinth:1KVo5zza".into(),
                "modrinth:bad-pack".into(),
                "curseforge:925200".into(),
            ],
            ..Default::default()
        };

        assert!(settings.is_project_blocked(Provider::Modrinth, "1kvo5zza", "other-slug"));
        assert!(settings.is_project_blocked(Provider::Modrinth, "ABCDEFGH", "BAD-PACK"));
        assert!(!settings.is_project_blocked(Provider::Modrinth, "other", "good-pack"));
        assert!(settings.is_project_blocked(Provider::Curseforge, "925200", "atm10"));
        assert!(!settings.is_project_blocked(Provider::Curseforge, "111111", "bad-pack"));
    }

    #[test]
    fn blocked_and_recommended_lists_roundtrip_via_serde_json() {
        let blocked = normalize_project_refs(["Modrinth:Foo_Bar", "CurseForge:42"]).unwrap();
        let recommended = normalize_project_refs(["Modrinth:1KVo5zza"]).unwrap();

        let json_blocked = serde_json::to_string(&blocked).unwrap();
        let json_rec = serde_json::to_string(&recommended).unwrap();
        let parsed_blocked: Vec<String> = serde_json::from_str(&json_blocked).unwrap();
        let parsed_rec: Vec<String> = serde_json::from_str(&json_rec).unwrap();

        assert_eq!(parsed_blocked, ["modrinth:foo_bar", "curseforge:42"]);
        assert_eq!(parsed_rec, ["modrinth:1kvo5zza"]);
    }
}
