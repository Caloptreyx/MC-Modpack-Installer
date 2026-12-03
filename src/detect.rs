//! Detects the mod loader, Minecraft version and installed modpack of a server
//! from its files (through Wings) and its egg.

use crate::providers::{Loader, ModpackSource, compare_game_versions, is_release_version};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shared::{
    State,
    models::{server::Server, server_variable::ServerVariable},
};
use std::{cmp::Ordering, sync::LazyLock};
use tokio::io::AsyncReadExt;
use utoipa::ToSchema;
use wings_api::client::WingsClient;

/// File written by the installation script, see `install.py`.
pub const MARKER_FILE: &str = ".modpack-installer.json";
const MAX_MARKER_SIZE: u64 = 2 * 1024 * 1024;
const MAX_LOG_SIZE: u64 = 256 * 1024;
const LIST_PAGE_SIZE: u64 = 250;
const LIST_MAX_PAGES: u64 = 4;

#[derive(ToSchema, Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum DetectionSource {
    /// Read from the marker of a modpack installed by this extension.
    Modpack,
    /// Derived from mod loader files on the server.
    Files,
    /// Derived from the server's egg and its variables.
    Egg,
}

#[derive(ToSchema, Serialize, Default, Debug, PartialEq, Eq)]
pub struct Detection {
    pub loader: Option<Loader>,
    pub minecraft_version: Option<String>,
    pub source: Option<DetectionSource>,
}

#[derive(ToSchema, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MissingFileDetail {
    pub file: String,
    pub project_id: u64,
    pub file_id: u64,
    pub url: String,
    #[serde(default)]
    pub sha1: Option<String>,
    #[serde(default)]
    pub fingerprint: Option<u64>,
}

#[derive(ToSchema, Serialize, Deserialize, Clone)]
pub struct InstalledModpack {
    #[serde(rename = "source")]
    pub provider: ModpackSource,
    pub project_id: String,
    pub version_id: String,
    pub name: String,
    #[serde(default)]
    pub version_name: String,
    pub icon_url: Option<String>,
    pub minecraft_version: Option<String>,
    pub loader: Option<Loader>,
    pub loader_version: Option<String>,
    pub installed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub removed_client_mods: Vec<String>,
    #[serde(default)]
    pub missing_files: Vec<String>,
    #[serde(default)]
    pub missing_file_details: Vec<MissingFileDetail>,
    #[serde(default)]
    pub preserved_configs: Vec<String>,
}

/// The marker of MC Version Chooser (gg.ir77.mcversionchooser), read for interoperability.
#[derive(Deserialize)]
struct VersionChooserMarker {
    #[serde(rename = "type")]
    kind: Option<String>,
    version: Option<String>,
}

#[derive(Clone, Debug)]
struct FileEntry {
    name: String,
    directory: bool,
    modified: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DetectionCandidate {
    loader: Loader,
    minecraft_version: Option<String>,
    source: DetectionSource,
    modified: DateTime<Utc>,
}

async fn read_file(
    client: &WingsClient,
    server: &mut Server,
    path: &str,
    limit: u64,
    enforce_remote_max_size: bool,
) -> Option<Vec<u8>> {
    if server.is_ignored(path, false) {
        return None;
    }

    let reader = client
        .get_servers_server_files_contents(
            server.uuid,
            &wings_api::servers_server_files_contents::get::Query {
                file: Some(path.into()),
                max_size: enforce_remote_max_size.then_some(limit),
                ignored: server.subuser_ignored_files.clone(),
                ..Default::default()
            },
        )
        .await
        .ok()?;

    let mut content = Vec::new();
    reader.take(limit).read_to_end(&mut content).await.ok()?;
    Some(content)
}

async fn list_directory(client: &WingsClient, server: &mut Server, directory: &str) -> Vec<FileEntry> {
    if server.is_ignored_subtree(directory) {
        return Vec::new();
    }

    let mut entries = Vec::new();
    for page in 1..=LIST_MAX_PAGES {
        let Ok(response) = client
            .get_servers_server_files_list(
                server.uuid,
                &wings_api::servers_server_files_list::get::Query {
                    directory: Some(directory.into()),
                    ignored: server.subuser_ignored_files.clone(),
                    per_page: Some(LIST_PAGE_SIZE),
                    page: Some(page),
                    ..Default::default()
                },
            )
            .await
        else {
            break;
        };

        let received = response.entries.len() as u64;
        entries.extend(response.entries.into_iter().map(|entry| FileEntry {
            name: entry.name.to_string(),
            directory: entry.directory,
            modified: entry.modified.with_timezone(&Utc),
        }));

        if received < LIST_PAGE_SIZE || entries.len() as u64 >= response.total {
            break;
        }
    }

    entries
}

/// Picks the most recently modified directory entry, breaking ties by newest Minecraft/loader version.
fn newest_directory(entries: &[FileEntry]) -> Option<&FileEntry> {
    entries
        .iter()
        .filter(|entry| entry.directory)
        .max_by(|a, b| {
            a.modified
                .cmp(&b.modified)
                .then_with(|| compare_game_versions(&a.name, &b.name))
        })
}

/// Selects the detection candidate with the newest modification timestamp.
/// Ties prefer the `.modpack-installer.json` marker written at the end of a modpack install.
fn select_latest_candidate(candidates: Vec<DetectionCandidate>) -> Option<DetectionCandidate> {
    candidates.into_iter().max_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| {
                let a_marker = a.source == DetectionSource::Modpack;
                let b_marker = b.source == DetectionSource::Modpack;
                a_marker.cmp(&b_marker)
            })
            .then_with(|| match (&a.minecraft_version, &b.minecraft_version) {
                (Some(av), Some(bv)) => compare_game_versions(av, bv),
                (Some(_), None) => Ordering::Greater,
                (None, Some(_)) => Ordering::Less,
                (None, None) => Ordering::Equal,
            })
    })
}

/// Maps a NeoForge version to its Minecraft release:
/// - `21.1.77` -> `1.21.1`, `20.4.237` -> `1.20.4`, `21.0.167` -> `1.21`
/// - `26.1.0.12-beta` -> `26.1`, `26.1.2.5` -> `26.1.2`, `26.0.0.1` -> `26.0`, `26.0.1.4` -> `26.0.1`
pub fn neoforge_minecraft_version(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    if major >= 25 {
        let third = parts.next();
        let fourth = parts.next();
        if let (Some(patch_str), Some(_build)) = (third, fourth)
            && let Ok(patch) = patch_str.parse::<u32>()
            && patch > 0
        {
            return Some(format!("{major}.{minor}.{patch}"));
        }
        return Some(format!("{major}.{minor}"));
    }
    Some(if minor == 0 {
        format!("1.{major}")
    } else {
        format!("1.{major}.{minor}")
    })
}

/// Parses a Forge shim jar filename (`forge-1.20.4-49.0.30-shim.jar` -> `1.20.4`).
fn forge_shim_version(filename: &str) -> Option<String> {
    let rest = filename.strip_prefix("forge-")?.strip_suffix("-shim.jar")?;
    let mc = rest.split('-').next()?;
    is_release_version(mc).then(|| mc.to_string())
}

/// Collects loader detection candidates from server files with their modification timestamps.
async fn collect_file_candidates(
    client: &WingsClient,
    server: &mut Server,
    root: &[FileEntry],
) -> Vec<DetectionCandidate> {
    let mut candidates = Vec::new();
    let find_entry = |name: &str| root.iter().find(|entry| entry.name == name);

    if find_entry("libraries").is_some() {
        let neoforge = list_directory(client, server, "/libraries/net/neoforged/neoforge").await;
        if let Some(entry) = newest_directory(&neoforge) {
            candidates.push(DetectionCandidate {
                loader: Loader::Neoforge,
                minecraft_version: neoforge_minecraft_version(&entry.name),
                source: DetectionSource::Files,
                modified: entry.modified,
            });
        }
        // NeoForge for 1.20.1 still uses the forge artifact under net/neoforged.
        let neoforged_forge = list_directory(client, server, "/libraries/net/neoforged/forge").await;
        if let Some(entry) = newest_directory(&neoforged_forge) {
            candidates.push(DetectionCandidate {
                loader: Loader::Neoforge,
                minecraft_version: entry
                    .name
                    .split('-')
                    .next()
                    .filter(|version| is_release_version(version))
                    .map(str::to_string),
                source: DetectionSource::Files,
                modified: entry.modified,
            });
        }
        let forge = list_directory(client, server, "/libraries/net/minecraftforge/forge").await;
        if let Some(entry) = newest_directory(&forge) {
            candidates.push(DetectionCandidate {
                loader: Loader::Forge,
                minecraft_version: entry
                    .name
                    .split('-')
                    .next()
                    .filter(|version| is_release_version(version))
                    .map(str::to_string),
                source: DetectionSource::Files,
                modified: entry.modified,
            });
        }
    }

    if let Some((entry, version)) = root
        .iter()
        .filter(|entry| !entry.directory)
        .filter_map(|entry| forge_shim_version(&entry.name).map(|version| (entry, version)))
        .max_by(|(a, av), (b, bv)| a.modified.cmp(&b.modified).then_with(|| compare_game_versions(av, bv)))
    {
        candidates.push(DetectionCandidate {
            loader: Loader::Forge,
            minecraft_version: Some(version),
            source: DetectionSource::Files,
            modified: entry.modified,
        });
    }

    if let Some(modified) = [".fabric", "fabric-server-launch.jar", "fabric-server-launcher.properties"]
        .into_iter()
        .filter_map(find_entry)
        .map(|entry| entry.modified)
        .max()
    {
        candidates.push(DetectionCandidate {
            loader: Loader::Fabric,
            minecraft_version: None,
            source: DetectionSource::Files,
            modified,
        });
    }

    if let Some(modified) = [".quilt", "quilt-server-launch.jar", "quilt-server-launcher.properties"]
        .into_iter()
        .filter_map(find_entry)
        .map(|entry| entry.modified)
        .max()
    {
        candidates.push(DetectionCandidate {
            loader: Loader::Quilt,
            minecraft_version: None,
            source: DetectionSource::Files,
            modified,
        });
    }

    if let Some(entry) = find_entry(".mcvc-type.json")
        && let Some(content) = read_file(client, server, ".mcvc-type.json", MAX_MARKER_SIZE, true).await
        && let Ok(marker) = serde_json::from_slice::<VersionChooserMarker>(&content)
        && let Some(loader) = marker.kind.as_deref().and_then(Loader::parse)
    {
        candidates.push(DetectionCandidate {
            loader,
            minecraft_version: marker.version.filter(|version| is_release_version(version)),
            source: DetectionSource::Files,
            modified: entry.modified,
        });
    }

    candidates
}

/// First Minecraft release named by a startup log line (vanilla/Forge/NeoForge, Fabric/Quilt, Paper-family).
fn log_minecraft_version(content: &str) -> Option<String> {
    static STARTING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?:Starting minecraft server version|Loading Minecraft|for Minecraft) (\S+)")
            .expect("invalid log regex")
    });

    STARTING
        .captures_iter(content)
        .map(|captures| captures[1].to_string())
        .find(|version| is_release_version(version))
}

async fn version_from_log(client: &WingsClient, server: &mut Server) -> Option<String> {
    // Do not enforce Wings's remote max_size check: logs/latest.log regularly exceeds 256 KiB,
    // and the Minecraft version banner appears near the start of the file. We stream only the
    // bounded head window locally via `AsyncReadExt::take(MAX_LOG_SIZE)`.
    let content = read_file(client, server, "logs/latest.log", MAX_LOG_SIZE, false).await?;
    log_minecraft_version(&String::from_utf8_lossy(&content))
}

/// Loader and Minecraft version hinted by the egg name and variables.
async fn detect_from_egg(state: &State, server: &Server) -> (Option<Loader>, Option<String>) {
    let name = server.egg.name.to_ascii_lowercase();
    let mut loader = if name.contains("neoforge") {
        Some(Loader::Neoforge)
    } else if name.contains("forge") {
        Some(Loader::Forge)
    } else if name.contains("fabric") {
        Some(Loader::Fabric)
    } else if name.contains("quilt") {
        Some(Loader::Quilt)
    } else {
        None
    };

    let mut minecraft_version = None;
    if let Ok(variables) =
        ServerVariable::all_by_server_uuid_egg_uuid(&state.database, server.uuid, server.egg.uuid).await
    {
        for variable in variables {
            let value = variable.value.trim();
            match variable.variable.env_variable.as_str() {
                "MINECRAFT_VERSION" | "MC_VERSION" | "VANILLA_VERSION" | "VERSION" | "GAME_VERSION"
                    if minecraft_version.is_none() && is_release_version(value) =>
                {
                    minecraft_version = Some(value.to_string());
                }
                "NEOFORGE_VERSION" if loader.is_none() && !value.is_empty() => loader = Some(Loader::Neoforge),
                "FORGE_VERSION" if loader.is_none() && !value.is_empty() => loader = Some(Loader::Forge),
                "FABRIC_VERSION" | "FABRIC_LOADER_VERSION" if loader.is_none() && !value.is_empty() => {
                    loader = Some(Loader::Fabric)
                }
                "QUILT_VERSION" | "QUILT_LOADER_VERSION" if loader.is_none() && !value.is_empty() => {
                    loader = Some(Loader::Quilt)
                }
                _ => {}
            }
        }
    }

    (loader, minecraft_version)
}

/// Fills missing loader / Minecraft version fields from startup logs and egg hints,
/// preserving accurate source attribution (`Files` for log-derived versions, `Egg` for egg hints).
fn merge_fallback_detection(
    detection: &mut Detection,
    log_version: Option<String>,
    egg_loader: Option<Loader>,
    egg_version: Option<String>,
) {
    if detection.loader.is_none()
        && let Some(loader) = egg_loader
    {
        detection.loader = Some(loader);
        if detection.source.is_none() {
            detection.source = Some(DetectionSource::Egg);
        }
    }

    if detection.minecraft_version.is_none() {
        if let Some(version) = log_version {
            detection.minecraft_version = Some(version);
            if detection.source.is_none() {
                detection.source = Some(DetectionSource::Files);
            }
        } else if let Some(version) = egg_version {
            detection.minecraft_version = Some(version);
            if detection.source.is_none() {
                detection.source = Some(DetectionSource::Egg);
            }
        }
    }
}

/// Detects the server's setup. Failures to reach Wings only reduce what can be detected.
pub async fn detect(state: &State, server: &mut Server) -> (Detection, Option<InstalledModpack>) {
    let client = match server.node.fetch_cached(&state.database).await {
        Ok(node) => node.api_client(&state.database).await.ok(),
        Err(_) => None,
    };

    let mut installed = None;
    let mut detection = Detection::default();

    if let Some(client) = &client {
        let root = list_directory(client, server, "/").await;
        let marker_entry = root.iter().find(|entry| entry.name == MARKER_FILE);

        if marker_entry.is_some() {
            installed = read_file(client, server, MARKER_FILE, MAX_MARKER_SIZE, true)
                .await
                .and_then(|content| serde_json::from_slice::<InstalledModpack>(&content).ok());
        }

        let mut candidates = collect_file_candidates(client, server, &root).await;
        if let Some(modpack) = &installed
            && let Some(loader) = modpack.loader
        {
            let modified = marker_entry
                .map(|entry| entry.modified)
                .or(modpack.installed_at)
                .unwrap_or_else(|| DateTime::from_timestamp(0, 0).expect("unix epoch"));
            candidates.push(DetectionCandidate {
                loader,
                minecraft_version: modpack.minecraft_version.clone(),
                source: DetectionSource::Modpack,
                modified,
            });
        }

        if let Some(winner) = select_latest_candidate(candidates) {
            detection = Detection {
                loader: Some(winner.loader),
                minecraft_version: winner.minecraft_version,
                source: Some(winner.source),
            };
        }
    }

    if detection.loader.is_none() || detection.minecraft_version.is_none() {
        let (egg_loader, egg_version) = detect_from_egg(state, server).await;
        let log_version = if detection.minecraft_version.is_none() {
            match &client {
                Some(client) => version_from_log(client, server).await,
                None => None,
            }
        } else {
            None
        };
        merge_fallback_detection(&mut detection, log_version, egg_loader, egg_version);
    }

    (detection, installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).unwrap()
    }

    #[test]
    fn neoforge_versions_map_to_minecraft_releases() {
        assert_eq!(neoforge_minecraft_version("21.1.77").as_deref(), Some("1.21.1"));
        assert_eq!(neoforge_minecraft_version("20.4.237").as_deref(), Some("1.20.4"));
        assert_eq!(neoforge_minecraft_version("21.0.167").as_deref(), Some("1.21"));
        assert_eq!(neoforge_minecraft_version("26.1.0.12-beta").as_deref(), Some("26.1"));
        assert_eq!(neoforge_minecraft_version("26.1.2.5").as_deref(), Some("26.1.2"));
        assert_eq!(neoforge_minecraft_version("26.1.2.10-beta").as_deref(), Some("26.1.2"));
        assert_eq!(neoforge_minecraft_version("26.0.0.1").as_deref(), Some("26.0"));
        assert_eq!(neoforge_minecraft_version("26.0.1.4").as_deref(), Some("26.0.1"));
        assert_eq!(neoforge_minecraft_version("26.0.5").as_deref(), Some("26.0"));
        assert_eq!(neoforge_minecraft_version("snapshot"), None);
    }

    #[test]
    fn mtime_precedence_supersedes_stale_marker_and_prefers_marker_on_tie() {
        // Stale modpack marker (t=100) superseded by newer NeoForge files (t=200)
        let winner = select_latest_candidate(vec![
            DetectionCandidate {
                loader: Loader::Fabric,
                minecraft_version: Some("1.20.1".into()),
                source: DetectionSource::Modpack,
                modified: ts(100),
            },
            DetectionCandidate {
                loader: Loader::Neoforge,
                minecraft_version: Some("1.21.1".into()),
                source: DetectionSource::Files,
                modified: ts(200),
            },
        ])
        .unwrap();
        assert_eq!(winner.loader, Loader::Neoforge);
        assert_eq!(winner.minecraft_version.as_deref(), Some("1.21.1"));
        assert_eq!(winner.source, DetectionSource::Files);

        // Same-timestamp install: marker wins tie over loader files
        let tied = select_latest_candidate(vec![
            DetectionCandidate {
                loader: Loader::Fabric,
                minecraft_version: None,
                source: DetectionSource::Files,
                modified: ts(300),
            },
            DetectionCandidate {
                loader: Loader::Fabric,
                minecraft_version: Some("1.21.4".into()),
                source: DetectionSource::Modpack,
                modified: ts(300),
            },
        ])
        .unwrap();
        assert_eq!(tied.source, DetectionSource::Modpack);
        assert_eq!(tied.minecraft_version.as_deref(), Some("1.21.4"));
    }

    #[test]
    fn fallback_source_attributes_log_versions_to_files_not_egg() {
        let mut detection = Detection::default();
        merge_fallback_detection(&mut detection, Some("1.21.1".into()), None, Some("1.20.1".into()));
        assert_eq!(detection.minecraft_version.as_deref(), Some("1.21.1"));
        assert_eq!(detection.source, Some(DetectionSource::Files));

        let mut egg_only = Detection::default();
        merge_fallback_detection(&mut egg_only, None, None, Some("1.20.1".into()));
        assert_eq!(egg_only.minecraft_version.as_deref(), Some("1.20.1"));
        assert_eq!(egg_only.source, Some(DetectionSource::Egg));
    }

    #[test]
    fn minecraft_versions_are_found_in_startup_logs() {
        for (line, version) in [
            ("[Server thread/INFO]: Starting minecraft server version 1.20.1", "1.20.1"),
            ("[main/INFO]: Loading Minecraft 1.21.1 with Fabric Loader 0.16.10", "1.21.1"),
            ("[bootstrap] Loading Paper 26.3-32-dev/26.3@0c803ba (2026-09-21) for Minecraft 26.3", "26.3"),
        ] {
            assert_eq!(log_minecraft_version(line).as_deref(), Some(version), "{line}");
        }
    }

    #[test]
    fn forge_shim_filenames_parse_minecraft_version() {
        assert_eq!(
            forge_shim_version("forge-1.20.4-49.0.30-shim.jar").as_deref(),
            Some("1.20.4")
        );
        assert_eq!(forge_shim_version("server.jar"), None);
    }

    #[test]
    fn installed_marker_parses() {
        let marker: InstalledModpack = serde_json::from_str(
            r#"{"source":"modrinth","project_id":"8Gbixvts","version_id":"nW5BtnR5","name":"Pack",
            "version_name":"5.0.5","icon_url":null,"minecraft_version":"1.21.11","loader":"fabric",
            "loader_version":"0.19.3","installed_at":"2026-09-27T18:26:11.221390+00:00",
            "managed":["mods"],"removed_client_mods":["a.jar"],"missing_files":[]}"#,
        )
        .unwrap();
        assert_eq!(marker.provider, ModpackSource::Modrinth);
        assert_eq!(marker.loader, Some(Loader::Fabric));
        assert_eq!(marker.removed_client_mods, ["a.jar"]);
        assert!(marker.missing_file_details.is_empty());
        assert!(marker.preserved_configs.is_empty());
    }

    #[test]
    fn installed_marker_parses_v020_fields_and_upload_source() {
        let marker: InstalledModpack = serde_json::from_str(
            r#"{"source":"upload","project_id":"upload","version_id":"1.0.0","name":"Custom Pack",
            "version_name":"1.0.0","icon_url":null,"minecraft_version":"1.21.1","loader":"neoforge",
            "loader_version":"21.1.77","installed_at":"2026-12-03T00:00:00+00:00",
            "managed":["mods","config"],"removed_client_mods":[],"missing_files":["a.jar"],
            "missing_file_details":[{"file":"a.jar","project_id":123,"file_id":456,
            "url":"https://www.curseforge.com/minecraft/mc-mods/a/files/456",
            "sha1":"0123456789abcdef0123456789abcdef01234567","fingerprint":3000000000}],
            "preserved_configs":["config/foo.toml"]}"#,
        )
        .unwrap();
        assert_eq!(marker.provider, ModpackSource::Upload);
        assert_eq!(marker.loader, Some(Loader::Neoforge));
        assert_eq!(marker.preserved_configs, ["config/foo.toml"]);
        assert_eq!(marker.missing_file_details.len(), 1);
        assert_eq!(marker.missing_file_details[0].project_id, 123);
        assert_eq!(marker.missing_file_details[0].fingerprint, Some(3000000000));
    }
}
