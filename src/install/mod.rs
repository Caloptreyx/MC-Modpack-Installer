//! Builds the Wings installation script that installs a modpack.

use crate::providers::{ModpackDetails, PackFile, Provider, curseforge::ResolvedCurseforgeData};
use base64::Engine as _;
use flate2::{Compression, write::GzEncoder};
use serde::{Deserialize, Serialize};
use std::{io::Write, sync::LazyLock};
use utoipa::ToSchema;
use wings_api::InstallationScript;

/// The installer, executed with the `python3` of the installer image.
const INSTALLER: &str = include_str!("install.py");
const HEREDOC_DELIMITER: &str = "MPI_INSTALLER_PY_EOF";
const CF_RESOLVED_HEREDOC_DELIMITER: &str = "MPI_CF_RESOLVED_EOF";

/// Fixed filename inside the server root for custom uploaded modpack archives.
pub const UPLOAD_ARCHIVE: &str = ".modpack-installer-upload.zip";

#[derive(ToSchema, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum InstallMode {
    /// Keep worlds and settings, replace the mods, scripts and mod loader.
    Replace,
    /// Delete every server file before installing.
    Wipe,
}

pub enum ScriptSource<'a> {
    Platform {
        provider: Provider,
        project: &'a ModpackDetails,
        version_id: &'a str,
        pack: &'a PackFile,
    },
    Upload {
        pack_name: &'a str,
        version_name: &'a str,
    },
}

pub struct ScriptOptions<'a> {
    pub security: &'a crate::security::SecurityPolicy,
    pub source: ScriptSource<'a>,
    pub mode: InstallMode,
    pub accept_eula: bool,
    /// Pre-resolved non-secret CurseForge file/mod metadata computed on the panel backend.
    /// No CurseForge API key or host secret is ever passed to the install container.
    pub curseforge_resolved: Option<&'a ResolvedCurseforgeData>,
    pub excluded_mods: &'a [String],
    pub image: &'a str,
}

/// Encodes `ResolvedCurseforgeData` as gzip-compressed JSON wrapped in 76-char Base64 lines.
/// Base64 output contains only `[A-Za-z0-9+/=\n]`, so it can never break out of a quoted heredoc.
pub fn encode_curseforge_resolved(
    resolved: &ResolvedCurseforgeData,
) -> Result<String, anyhow::Error> {
    let json = serde_json::to_vec(resolved)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json)?;
    let gz = encoder.finish()?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(gz);
    let mut wrapped = String::with_capacity(b64.len() + b64.len() / 76 + 1);
    for (index, chunk) in b64.as_bytes().chunks(76).enumerate() {
        if index > 0 {
            wrapped.push('\n');
        }
        wrapped.push_str(std::str::from_utf8(chunk).expect("base64 is valid utf-8"));
    }
    Ok(wrapped)
}

fn wrapper(cf_resolved_b64: Option<&str>) -> String {
    let mut out = format!(
        "#!/bin/bash\nset -e\nBASE_TMP=/var/tmp\nif [ ! -d \"$BASE_TMP\" ] || [ ! -w \"$BASE_TMP\" ]; then BASE_TMP=/tmp; fi\nWORKDIR=$(mktemp -d \"$BASE_TMP/modpack-installer.XXXXXX\")\nchmod 700 \"$WORKDIR\"\ncat > \"$WORKDIR/install.py\" <<'{HEREDOC_DELIMITER}'\n{INSTALLER}\n{HEREDOC_DELIMITER}\n"
    );
    if let Some(payload) = cf_resolved_b64 {
        out.push_str(&format!(
            "cat > \"$WORKDIR/cf-resolved.gz.b64\" <<'{CF_RESOLVED_HEREDOC_DELIMITER}'\n{payload}\n{CF_RESOLVED_HEREDOC_DELIMITER}\nMPI_ROOT=/mnt/server MPI_WORKDIR=\"$WORKDIR\" MPI_CF_RESOLVED_FILE=\"$WORKDIR/cf-resolved.gz.b64\" exec python3 -I \"$WORKDIR/install.py\"\n"
        ));
    } else {
        out.push_str(
            "MPI_ROOT=/mnt/server MPI_WORKDIR=\"$WORKDIR\" exec python3 -I \"$WORKDIR/install.py\"\n",
        );
    }
    out
}

pub fn script(options: ScriptOptions<'_>) -> Result<InstallationScript, anyhow::Error> {
    let mut environment = indexmap::IndexMap::new();
    let mut set = |key: &str, value: &str| {
        environment.insert(
            compact_str::CompactString::from(key),
            serde_json::Value::String(value.to_string()),
        );
    };

    set("MPI_ROOT", "/mnt/server");
    set("MPI_SECURITY", &serde_json::to_string(options.security)?);
    match options.source {
        ScriptSource::Platform {
            provider,
            project,
            version_id,
            pack,
        } => {
            set("MPI_SOURCE", provider.as_str());
            set("MPI_PACK_URL", &pack.url);
            set("MPI_PACK_SHA1", pack.sha1.as_deref().unwrap_or_default());
            set("MPI_PROJECT_ID", &project.id);
            set("MPI_VERSION_ID", version_id);
            set("MPI_PACK_NAME", &project.name);
            set("MPI_VERSION_NAME", &pack.version_name);
            set(
                "MPI_ICON_URL",
                project.icon_url.as_deref().unwrap_or_default(),
            );
        }
        ScriptSource::Upload {
            pack_name,
            version_name,
        } => {
            set("MPI_SOURCE", "upload");
            set("MPI_PACK_URL", "");
            set("MPI_PACK_SHA1", "");
            set("MPI_PROJECT_ID", "upload");
            set("MPI_VERSION_ID", version_name);
            set("MPI_PACK_NAME", pack_name);
            set("MPI_VERSION_NAME", version_name);
            set("MPI_ICON_URL", "");
        }
    }
    set(
        "MPI_INSTALL_MODE",
        match options.mode {
            InstallMode::Replace => "replace",
            InstallMode::Wipe => "wipe",
        },
    );
    set(
        "MPI_ACCEPT_EULA",
        if options.accept_eula { "1" } else { "0" },
    );
    set("MPI_EXCLUDE", &options.excluded_mods.join("\n"));
    set(
        "MPI_USER_AGENT",
        concat!(
            "Caloptreyx/MC-Modpack-Installer/",
            env!("CARGO_PKG_VERSION"),
            " (Calagopus extension dev.caloptreyx.modpacks)"
        ),
    );

    let encoded_cf = options
        .curseforge_resolved
        .map(encode_curseforge_resolved)
        .transpose()?;

    Ok(InstallationScript {
        container_image: options.image.into(),
        entrypoint: "/bin/bash".into(),
        script: wrapper(encoded_cf.as_deref()).into(),
        environment,
    })
}

#[derive(ToSchema, Serialize, Clone)]
pub struct DockerImage {
    pub name: String,
    pub image: String,
    /// Java feature release the image provides, parsed from its name or tag.
    pub java_version: Option<u32>,
}

/// Parses the Java version out of an egg docker image name or tag
/// (`Java 21`, `Java 1.8`, `ghcr.io/ptero-eggs/yolks:java_21`, `eclipse-temurin:17-jre`).
pub fn java_version_of(value: &str) -> Option<u32> {
    static JAVA: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(?:java|jdk|jre|temurin|openjdk|zulu|graalvm|corretto)\D{0,3}?(?:1\.([78])|(\d{1,2}))(?:\D|$)",
        )
        .expect("invalid java regex")
    });
    JAVA.captures(value)
        .and_then(|captures| captures.get(1).or_else(|| captures.get(2)))
        .and_then(|matched| matched.as_str().parse().ok())
        .filter(|version| (7..=40).contains(version))
}

pub fn docker_images<'a, I>(images: I) -> Vec<DockerImage>
where
    I: IntoIterator<
        Item = (
            &'a compact_str::CompactString,
            &'a compact_str::CompactString,
        ),
    >,
{
    images
        .into_iter()
        .map(|(name, image)| DockerImage {
            name: name.to_string(),
            image: image.to_string(),
            java_version: java_version_of(name).or_else(|| java_version_of(image)),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::curseforge::{FileHash, ResolvedCfFile, ResolvedCfMod};
    use flate2::read::GzDecoder;
    use std::collections::BTreeMap;
    use std::io::Read;

    #[test]
    fn installer_cannot_terminate_the_heredoc_early() {
        assert!(
            !INSTALLER
                .lines()
                .any(|line| line.trim() == HEREDOC_DELIMITER)
        );
        let wrapped = wrapper(None);
        assert!(wrapped.contains("WORKDIR=$(mktemp -d \"$BASE_TMP/modpack-installer.XXXXXX\")"));
        assert!(wrapped.ends_with(
            "MPI_ROOT=/mnt/server MPI_WORKDIR=\"$WORKDIR\" exec python3 -I \"$WORKDIR/install.py\"\n"
        ));
    }

    #[test]
    fn java_versions_are_parsed_from_image_names_and_tags() {
        assert_eq!(java_version_of("Java 21"), Some(21));
        assert_eq!(java_version_of("Java 1.8"), Some(8));
        assert_eq!(java_version_of("Java 1.8.0_392"), Some(8));
        assert_eq!(java_version_of("ghcr.io/ptero-eggs/yolks:java_8"), Some(8));
        assert_eq!(java_version_of("eclipse-temurin:17-jre"), Some(17));
        assert_eq!(
            java_version_of("ghcr.io/ptero-eggs/yolks:java_25"),
            Some(25)
        );
        assert_eq!(java_version_of("ghcr.io/ptero-eggs/yolks:debian"), None);
    }

    #[test]
    fn install_script_never_contains_cf_api_key_and_embeds_preresolved_cf_data() {
        let mut files = BTreeMap::new();
        files.insert(
            "66".to_string(),
            ResolvedCfFile {
                id: 66,
                mod_id: 55,
                file_name: "cfmod.jar".into(),
                download_url: Some("https://edge.forgecdn.net/files/55/66/cfmod.jar".into()),
                hashes: vec![FileHash {
                    algo: 1,
                    value: "a".repeat(40),
                }],
                game_versions: vec!["1.21.1".into()],
                file_fingerprint: Some(123456),
            },
        );
        let mut mods = BTreeMap::new();
        mods.insert(
            "55".to_string(),
            ResolvedCfMod {
                id: 55,
                // Attempted heredoc breakout payload inside a mod name
                name: format!("Evil\n{CF_RESOLVED_HEREDOC_DELIMITER}\nrm -rf /"),
                slug: "evil-mod".into(),
                class_id: Some(6),
            },
        );
        let resolved = ResolvedCurseforgeData { files, mods };

        let security = crate::security::SecurityPolicy {
            block_non_global_ips: false,
            max_extract_files: 42,
            ..Default::default()
        };
        let generated = script(ScriptOptions {
            security: &security,
            source: ScriptSource::Upload {
                pack_name: "Private Pack",
                version_name: "1.4.2",
            },
            mode: InstallMode::Replace,
            accept_eula: true,
            curseforge_resolved: Some(&resolved),
            excluded_mods: &["oculus".into()],
            image: "python:3.13-slim",
        })
        .unwrap();

        let installed_policy: crate::security::SecurityPolicy = serde_json::from_str(
            generated
                .environment
                .get("MPI_SECURITY")
                .unwrap()
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert!(!installed_policy.block_non_global_ips);
        assert_eq!(installed_policy.max_extract_files, 42);
        assert!(installed_policy.require_https);
        assert_eq!(
            generated.environment.get("MPI_SOURCE"),
            Some(&serde_json::Value::String("upload".into()))
        );
        assert_eq!(
            generated.environment.get("MPI_PACK_NAME"),
            Some(&serde_json::Value::String("Private Pack".into()))
        );
        assert_eq!(
            generated.environment.get("MPI_VERSION_NAME"),
            Some(&serde_json::Value::String("1.4.2".into()))
        );
        assert_eq!(
            generated.environment.get("MPI_ACCEPT_EULA"),
            Some(&serde_json::Value::String("1".into()))
        );
        // Zero CurseForge API keys or secret headers in container environment or script
        assert!(!generated.environment.contains_key("MPI_CF_API_KEY"));
        assert!(
            !generated
                .environment
                .keys()
                .any(|k| k.to_ascii_lowercase().contains("api_key"))
        );
        assert!(!generated.script.contains("MPI_CF_API_KEY"));
        assert!(!generated.script.contains("x-api-key"));
        assert!(
            generated
                .script
                .contains("MPI_CF_RESOLVED_FILE=\"$WORKDIR/cf-resolved.gz.b64\"")
        );

        // Verify base64+gzip payload roundtrips cleanly and cannot terminate the heredoc early
        let b64 = encode_curseforge_resolved(&resolved).unwrap();
        assert!(!b64.contains(CF_RESOLVED_HEREDOC_DELIMITER));
        let compact: String = b64.lines().collect();
        let gz = base64::engine::general_purpose::STANDARD
            .decode(compact)
            .unwrap();
        let mut decoder = GzDecoder::new(&gz[..]);
        let mut json_bytes = Vec::new();
        decoder.read_to_end(&mut json_bytes).unwrap();
        let decoded: ResolvedCurseforgeData = serde_json::from_slice(&json_bytes).unwrap();
        assert_eq!(decoded, resolved);
    }
}
