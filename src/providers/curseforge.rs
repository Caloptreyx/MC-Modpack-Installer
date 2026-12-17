//! CurseForge Core API client (https://docs.curseforge.com/rest-api/).
//!
//! Every request needs the API key configured by an administrator; it never
//! leaves the panel backend.

use super::{
    CACHE_TTL, CLIENT, Category, Filters, GalleryImage, LONG_CACHE_TTL, Loader, ModpackDetails,
    ModpackSummary, ModpackVersion, PackFile, ProjectLink, Provider, ReleaseType, SearchQuery,
    SortMode, TextFormat, VersionDetails, canonical_cache_key, fetch_json, non_empty,
    safe_http_url, sort_game_versions, sorted_loaders, user_error,
};
use axum::http::StatusCode;
use futures_util::{StreamExt, TryStreamExt};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use shared::{State, models::Pagination};
use std::collections::{BTreeMap, BTreeSet};

const API: &str = "https://api.curseforge.com";
const PLATFORM: &str = "CurseForge";
const MINECRAFT_GAME_ID: &str = "432";
const MODPACKS_CLASS_ID: i64 = 4471;
/// CurseForge rejects searches where `index + pageSize` exceeds this.
const MAX_SEARCH_WINDOW: i64 = 10_000;
/// Upper bound of files loaded for a single modpack.
const MAX_FILES: i64 = 2_000;
const FILES_PAGE_SIZE: i64 = 50;
pub const PACK_HOSTS: &[&str] = &[
    "edge.forgecdn.net",
    "mediafilez.forgecdn.net",
    "media.forgecdn.net",
];

type Timestamp = chrono::DateTime<chrono::Utc>;

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct PagedEnvelope<T> {
    data: Vec<T>,
    pagination: CfPagination,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfPagination {
    #[serde(default)]
    total_count: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mod {
    id: i64,
    name: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    links: Links,
    #[serde(default)]
    download_count: f64,
    #[serde(default)]
    thumbs_up_count: i64,
    class_id: Option<i64>,
    #[serde(default)]
    categories: Vec<CfCategory>,
    #[serde(default)]
    authors: Vec<Author>,
    logo: Option<Asset>,
    #[serde(default)]
    screenshots: Vec<Asset>,
    #[serde(default)]
    latest_files_indexes: Vec<FileIndex>,
    date_created: Option<Timestamp>,
    date_modified: Option<Timestamp>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Links {
    website_url: Option<String>,
    wiki_url: Option<String>,
    issues_url: Option<String>,
    source_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfCategory {
    id: i64,
    name: String,
    #[serde(default)]
    is_class: Option<bool>,
}

#[derive(Deserialize)]
struct Author {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    thumbnail_url: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileIndex {
    game_version: String,
    mod_loader: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    id: i64,
    mod_id: i64,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    file_name: String,
    release_type: i64,
    #[serde(default)]
    hashes: Vec<FileHash>,
    file_date: Timestamp,
    #[serde(default)]
    file_length: i64,
    #[serde(default)]
    download_count: f64,
    download_url: Option<String>,
    #[serde(default)]
    game_versions: Vec<String>,
    #[serde(default)]
    is_server_pack: Option<bool>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct FileHash {
    pub value: String,
    pub algo: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchFile {
    id: i64,
    mod_id: i64,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    hashes: Vec<FileHash>,
    download_url: Option<String>,
    #[serde(default)]
    game_versions: Vec<String>,
    #[serde(default)]
    file_fingerprint: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchMod {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: String,
    class_id: Option<i64>,
}

/// Minimal non-secret CurseForge file metadata pre-resolved on the panel backend
/// and passed to the install container so `MPI_CF_API_KEY` never leaves the panel.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedCfFile {
    pub id: i64,
    pub mod_id: i64,
    pub file_name: String,
    pub download_url: Option<String>,
    pub hashes: Vec<FileHash>,
    pub game_versions: Vec<String>,
    pub file_fingerprint: Option<u64>,
}

/// Minimal non-secret CurseForge mod metadata pre-resolved on the panel backend.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedCfMod {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub class_id: Option<i64>,
}

/// Pre-resolved CurseForge lookup tables passed into the install container without any API key.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedCurseforgeData {
    pub files: BTreeMap<String, ResolvedCfFile>,
    pub mods: BTreeMap<String, ResolvedCfMod>,
}

#[derive(Deserialize)]
struct CfManifest {
    #[serde(default)]
    files: Vec<CfManifestFile>,
}

fn default_required() -> bool {
    true
}

#[derive(Deserialize)]
struct CfManifestFile {
    #[serde(rename = "projectID")]
    project_id: i64,
    #[serde(rename = "fileID")]
    file_id: i64,
    #[serde(default = "default_required")]
    required: bool,
}

const BATCH_LOOKUP_SIZE: usize = 500;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MinecraftVersion {
    version_string: String,
}

/// Validates that a CurseForge API key is a valid HTTP header value and marks it sensitive
/// so reqwest/http never logs its contents in debug output.
pub fn api_key_header(key: &str) -> Result<HeaderValue, anyhow::Error> {
    let mut header = HeaderValue::from_str(key).map_err(|_| {
        user_error(
            "the CurseForge API key contains invalid header characters",
            StatusCode::BAD_REQUEST,
        )
    })?;
    header.set_sensitive(true);
    Ok(header)
}

fn request(key: &str, path: &str) -> Result<reqwest::RequestBuilder, anyhow::Error> {
    Ok(CLIENT
        .get(format!("{API}{path}"))
        .header("x-api-key", api_key_header(key)?)
        .header("Accept", "application/json"))
}

fn post_request(key: &str, path: &str) -> Result<reqwest::RequestBuilder, anyhow::Error> {
    Ok(CLIENT
        .post(format!("{API}{path}"))
        .header("x-api-key", api_key_header(key)?)
        .header("Accept", "application/json"))
}

/// CurseForge mod ids are numeric; reject anything else before building URLs.
fn parse_id(id: &str) -> Result<i64, anyhow::Error> {
    id.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| user_error("invalid CurseForge id", StatusCode::NOT_FOUND))
}

fn loader_from_type(mod_loader: i64) -> Option<Loader> {
    match mod_loader {
        1 => Some(Loader::Forge),
        4 => Some(Loader::Fabric),
        5 => Some(Loader::Quilt),
        6 => Some(Loader::Neoforge),
        _ => None,
    }
}

fn loader_type(loader: Loader) -> &'static str {
    match loader {
        Loader::Forge => "1",
        Loader::Fabric => "4",
        Loader::Quilt => "5",
        Loader::Neoforge => "6",
    }
}

fn icon_of(logo: Option<Asset>) -> Option<String> {
    logo.and_then(|logo| safe_http_url(logo.thumbnail_url).or_else(|| safe_http_url(logo.url)))
}

fn project_url(project: &Mod) -> String {
    safe_http_url(project.links.website_url.clone()).unwrap_or_else(|| {
        format!(
            "https://www.curseforge.com/minecraft/modpacks/{}",
            project.slug
        )
    })
}

fn summarize(project: Mod) -> ModpackSummary {
    let url = project_url(&project);
    ModpackSummary {
        provider: Provider::Curseforge,
        id: project.id.to_string(),
        slug: project.slug,
        name: project.name,
        summary: project.summary,
        author: project
            .authors
            .into_iter()
            .next()
            .map(|author| author.name)
            .unwrap_or_default(),
        icon_url: icon_of(project.logo),
        downloads: project.download_count as i64,
        follows: project.thumbs_up_count,
        categories: project
            .categories
            .into_iter()
            .filter(|category| category.is_class != Some(true))
            .map(|category| category.name)
            .collect(),
        loaders: sorted_loaders(
            project
                .latest_files_indexes
                .iter()
                .filter_map(|index| index.mod_loader.and_then(loader_from_type)),
        ),
        game_versions: sort_game_versions(
            project
                .latest_files_indexes
                .into_iter()
                .map(|index| index.game_version),
        ),
        updated: project.date_modified,
        client_only: false,
        url,
    }
}

pub async fn search(
    state: &State,
    key: &str,
    query: &SearchQuery,
) -> Result<Pagination<ModpackSummary>, anyhow::Error> {
    let index = query.page.saturating_sub(1).saturating_mul(query.per_page);
    if index.saturating_add(query.per_page) > MAX_SEARCH_WINDOW {
        return Ok(Pagination {
            total: MAX_SEARCH_WINDOW,
            per_page: query.per_page,
            page: query.page,
            data: Vec::new(),
        });
    }

    let mut params: Vec<(&str, String)> = vec![
        ("gameId", MINECRAFT_GAME_ID.to_string()),
        ("classId", MODPACKS_CLASS_ID.to_string()),
        ("sortOrder", "desc".to_string()),
        ("index", index.to_string()),
        ("pageSize", query.per_page.to_string()),
        (
            "sortField",
            match query.sort {
                // CurseForge has no relevance order; popularity is what its website uses.
                SortMode::Relevance => "2",
                SortMode::Downloads => "6",
                SortMode::Follows => "12",
                SortMode::Newest => "11",
                SortMode::Updated => "3",
            }
            .to_string(),
        ),
    ];
    if let Some(text) = &query.query {
        params.push(("searchFilter", text.clone()));
    }
    if let Some(game_version) = &query.game_version {
        params.push(("gameVersion", game_version.clone()));
    }
    if let Some(loader) = query.loader {
        params.push(("modLoaderType", loader_type(loader).to_string()));
    }
    if let Some(category) = &query.category {
        params.push(("categoryId", parse_id(category)?.to_string()));
    }

    let key_pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let cache_key = canonical_cache_key("modpacks::curseforge::search", &key_pairs);
    let key = key.to_string();

    let (total, data): (i64, Vec<ModpackSummary>) = state
        .cache
        .cached(&cache_key, CACHE_TTL, || async move {
            let response: PagedEnvelope<Mod> =
                fetch_json(request(&key, "/v1/mods/search")?.query(&params), PLATFORM).await?;

            Ok::<_, anyhow::Error>((
                response.pagination.total_count.min(MAX_SEARCH_WINDOW),
                response.data.into_iter().map(summarize).collect(),
            ))
        })
        .await?;

    Ok(Pagination {
        total,
        per_page: query.per_page,
        page: query.page,
        data,
    })
}

pub async fn filters(state: &State, key: &str) -> Result<Filters, anyhow::Error> {
    let key = key.to_string();
    state
        .cache
        .cached(
            "modpacks::curseforge::filters",
            LONG_CACHE_TTL,
            || async move {
                let categories_req = request(&key, "/v1/categories")?.query(&[
                    ("gameId", MINECRAFT_GAME_ID),
                    ("classId", &MODPACKS_CLASS_ID.to_string()),
                ]);
                let versions_req = request(&key, "/v1/minecraft/version")?;
                let (categories, versions): (
                    Envelope<Vec<CfCategory>>,
                    Envelope<Vec<MinecraftVersion>>,
                ) = tokio::try_join!(
                    fetch_json(categories_req, PLATFORM),
                    fetch_json(versions_req, PLATFORM),
                )?;

                let mut categories: Vec<Category> = categories
                    .data
                    .into_iter()
                    .filter(|category| category.is_class != Some(true))
                    .map(|category| Category {
                        id: category.id.to_string(),
                        name: category.name,
                    })
                    .collect();
                categories.sort_by(|a, b| a.name.cmp(&b.name));

                Ok::<_, anyhow::Error>(Filters {
                    categories,
                    game_versions: sort_game_versions(
                        versions
                            .data
                            .into_iter()
                            .map(|version| version.version_string),
                    ),
                    loaders: Loader::ALL.to_vec(),
                })
            },
        )
        .await
}

async fn fetch_mod(key: &str, id: i64) -> Result<Mod, anyhow::Error> {
    let project: Envelope<Mod> =
        fetch_json(request(key, &format!("/v1/mods/{id}"))?, PLATFORM).await?;
    if project.data.class_id != Some(MODPACKS_CLASS_ID) {
        return Err(user_error(
            "this project is not a modpack",
            StatusCode::NOT_FOUND,
        ));
    }
    Ok(project.data)
}

pub async fn project(state: &State, key: &str, id: &str) -> Result<ModpackDetails, anyhow::Error> {
    let id = parse_id(id)?;
    let id_str = id.to_string();
    let cache_key = canonical_cache_key("modpacks::curseforge::project", &[("id", &id_str)]);
    let key = key.to_string();
    state
        .cache
        .cached(&cache_key, CACHE_TTL, || async move {
            let desc_req = request(&key, &format!("/v1/mods/{id}/description"))?;
            let (project, description): (Mod, Envelope<String>) =
                tokio::try_join!(fetch_mod(&key, id), fetch_json(desc_req, PLATFORM),)?;

            let mut links = Vec::new();
            for (kind, url) in [
                ("website", project.links.website_url.clone()),
                ("source", project.links.source_url.clone()),
                ("issues", project.links.issues_url.clone()),
                ("wiki", project.links.wiki_url.clone()),
            ] {
                if let Some(url) = safe_http_url(url) {
                    links.push(ProjectLink {
                        kind: kind.to_string(),
                        url,
                    });
                }
            }

            let created = project.date_created;
            let authors: Vec<String> = project
                .authors
                .iter()
                .map(|author| author.name.clone())
                .collect();
            let gallery = project
                .screenshots
                .iter()
                .filter_map(|image| {
                    Some(GalleryImage {
                        url: safe_http_url(image.url.clone())?,
                        title: non_empty(image.title.clone()),
                        description: non_empty(image.description.clone()),
                    })
                })
                .collect();
            let summary = summarize(project);

            Ok::<_, anyhow::Error>(ModpackDetails {
                provider: Provider::Curseforge,
                id: summary.id,
                slug: summary.slug,
                name: summary.name,
                summary: summary.summary,
                authors,
                icon_url: summary.icon_url,
                downloads: summary.downloads,
                follows: summary.follows,
                categories: summary.categories,
                loaders: summary.loaders,
                game_versions: summary.game_versions,
                created,
                updated: summary.updated,
                client_only: false,
                license: None,
                url: summary.url,
                body: description.data,
                body_format: TextFormat::Html,
                gallery,
                links,
            })
        })
        .await
}

#[cfg(test)]
fn map_file(file: File) -> ModpackVersion {
    map_file_with_policy(file, &crate::security::SecurityPolicy::default())
}

fn map_file_with_policy(file: File, security: &crate::security::SecurityPolicy) -> ModpackVersion {
    let (mut loaders, mut game_versions) = (Vec::new(), Vec::new());
    for value in file.game_versions {
        match Loader::parse(&value) {
            Some(loader) => loaders.push(loader),
            None => game_versions.push(value),
        }
    }
    let name = file
        .file_name
        .strip_suffix(".zip")
        .unwrap_or(&file.file_name)
        .to_string();

    ModpackVersion {
        id: file.id.to_string(),
        name: if file.display_name.is_empty() {
            name.clone()
        } else {
            file.display_name
        },
        version_number: name,
        release_type: match file.release_type {
            2 => ReleaseType::Beta,
            3 => ReleaseType::Alpha,
            _ => ReleaseType::Release,
        },
        game_versions: sort_game_versions(game_versions),
        loaders: sorted_loaders(loaders),
        published: file.file_date,
        downloads: file.download_count as i64,
        downloadable: file
            .download_url
            .as_deref()
            .is_some_and(|url| security.allows_url(url, PACK_HOSTS)),
        file_name: file.file_name,
        file_size: file.file_length,
    }
}

pub async fn versions(
    state: &State,
    key: &str,
    project_id: &str,
) -> Result<Vec<ModpackVersion>, anyhow::Error> {
    let security = crate::settings::load(state).await?.security;
    let policy_key = serde_json::to_string(&security)?;
    let id = parse_id(project_id)?;
    let id_str = id.to_string();
    let cache_key = canonical_cache_key(
        "modpacks::curseforge::versions",
        &[("project", &id_str), ("security", &policy_key)],
    );
    let key = key.to_string();
    state
        .cache
        .cached(&cache_key, CACHE_TTL, || async move {
            let first: PagedEnvelope<File> = fetch_json(
                request(&key, &format!("/v1/mods/{id}/files"))?.query(&[
                    ("index", "0".to_string()),
                    ("pageSize", FILES_PAGE_SIZE.to_string()),
                ]),
                PLATFORM,
            )
            .await?;

            let received = first.data.len() as i64;
            let total = first.pagination.total_count.min(MAX_FILES);
            let mut files = first.data;

            if received >= FILES_PAGE_SIZE && FILES_PAGE_SIZE < total {
                let offsets: Vec<i64> = (FILES_PAGE_SIZE..total)
                    .step_by(FILES_PAGE_SIZE as usize)
                    .collect();
                let pages: Vec<PagedEnvelope<File>> = futures_util::stream::iter(offsets)
                    .map(|index| {
                        let key = key.clone();
                        async move {
                            let req = request(&key, &format!("/v1/mods/{id}/files"))?.query(&[
                                ("index", index.to_string()),
                                ("pageSize", FILES_PAGE_SIZE.to_string()),
                            ]);
                            fetch_json::<PagedEnvelope<File>>(req, PLATFORM).await
                        }
                    })
                    .buffered(3)
                    .try_collect()
                    .await?;

                for page in pages {
                    files.extend(page.data);
                }
            }

            let mut versions: Vec<ModpackVersion> = files
                .into_iter()
                .filter(|file| file.is_server_pack != Some(true))
                .map(|file| map_file_with_policy(file, &security))
                .collect();
            versions.sort_by_key(|version| std::cmp::Reverse(version.published));

            Ok::<_, anyhow::Error>(versions)
        })
        .await
}

async fn fetch_file(key: &str, project_id: i64, file_id: i64) -> Result<File, anyhow::Error> {
    let file: Envelope<File> = fetch_json(
        request(key, &format!("/v1/mods/{project_id}/files/{file_id}"))?,
        PLATFORM,
    )
    .await?;
    if file.data.mod_id != project_id || file.data.is_server_pack == Some(true) {
        return Err(user_error(
            "this version does not belong to the modpack",
            StatusCode::NOT_FOUND,
        ));
    }
    Ok(file.data)
}

pub async fn version(
    state: &State,
    key: &str,
    project_id: &str,
    version_id: &str,
) -> Result<VersionDetails, anyhow::Error> {
    let security = crate::settings::load(state).await?.security;
    let policy_key = serde_json::to_string(&security)?;
    let (project_id, file_id) = (parse_id(project_id)?, parse_id(version_id)?);
    let (project_str, file_str) = (project_id.to_string(), file_id.to_string());
    let cache_key = canonical_cache_key(
        "modpacks::curseforge::version",
        &[
            ("project", &project_str),
            ("file", &file_str),
            ("security", &policy_key),
        ],
    );
    let key = key.to_string();
    state
        .cache
        .cached(&cache_key, CACHE_TTL, || async move {
            let changelog_req = request(
                &key,
                &format!("/v1/mods/{project_id}/files/{file_id}/changelog"),
            )?;
            let (file, changelog): (File, Envelope<String>) = tokio::try_join!(
                fetch_file(&key, project_id, file_id),
                fetch_json(changelog_req, PLATFORM),
            )?;

            Ok::<_, anyhow::Error>(VersionDetails {
                version: map_file_with_policy(file, &security),
                changelog: changelog.data,
                changelog_format: TextFormat::Html,
            })
        })
        .await
}

pub async fn pack_file(
    key: &str,
    project_id: &str,
    version_id: &str,
    security: &crate::security::SecurityPolicy,
) -> Result<PackFile, anyhow::Error> {
    let file = fetch_file(key, parse_id(project_id)?, parse_id(version_id)?).await?;
    let url = file
        .download_url
        .filter(|url| security.allows_url(url, PACK_HOSTS))
        .ok_or_else(|| {
            user_error(
                "the author of this modpack does not allow third-party downloads of this version",
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        })?;

    Ok(PackFile {
        version_name: if file.display_name.is_empty() {
            file.file_name
        } else {
            file.display_name
        },
        url,
        sha1: file
            .hashes
            .into_iter()
            .find(|hash| hash.algo == 1)
            .map(|hash| hash.value),
    })
}

/// Parses required `(projectID, fileID)` entries from a CurseForge `manifest.json`,
/// returning deduplicated, sorted `(file_ids, mod_ids)` plus the original `(project_id, file_id)` pairs.
pub fn parse_manifest_ids(
    manifest_bytes: &[u8],
    security: &crate::security::SecurityPolicy,
) -> Result<(Vec<i64>, Vec<i64>, Vec<(i64, i64)>), anyhow::Error> {
    let manifest: CfManifest = serde_json::from_slice(manifest_bytes).map_err(|_| {
        user_error(
            "could not parse manifest.json in the modpack archive",
            StatusCode::BAD_REQUEST,
        )
    })?;

    let mut file_ids = BTreeSet::new();
    let mut mod_ids = BTreeSet::new();
    let mut pairs = Vec::new();
    for entry in manifest.files {
        if !entry.required {
            continue;
        }
        if entry.project_id <= 0 || entry.file_id <= 0 {
            return Err(user_error(
                "manifest.json contains an invalid CurseForge projectID or fileID",
                StatusCode::BAD_REQUEST,
            ));
        }
        file_ids.insert(entry.file_id);
        mod_ids.insert(entry.project_id);
        pairs.push((entry.project_id, entry.file_id));
        if file_ids.len() as u64 > security.panel_max_curseforge_files
            || mod_ids.len() as u64 > security.panel_max_curseforge_files
        {
            return Err(user_error(
                format!(
                    "modpack manifest exceeds the maximum of {} CurseForge files",
                    security.panel_max_curseforge_files
                ),
                StatusCode::BAD_REQUEST,
            ));
        }
    }

    Ok((
        file_ids.into_iter().collect(),
        mod_ids.into_iter().collect(),
        pairs,
    ))
}

fn sanitize_batch_file(
    file: BatchFile,
    security: &crate::security::SecurityPolicy,
) -> ResolvedCfFile {
    let download_url = file
        .download_url
        .filter(|url| security.allows_url(url, PACK_HOSTS));
    let hashes = file
        .hashes
        .into_iter()
        .filter(|hash| matches!(hash.algo, 1 | 2) && !hash.value.trim().is_empty())
        .map(|hash| FileHash {
            algo: hash.algo,
            value: hash.value.trim().to_ascii_lowercase(),
        })
        .collect();
    ResolvedCfFile {
        id: file.id,
        mod_id: file.mod_id,
        file_name: file.file_name,
        download_url,
        hashes,
        game_versions: file.game_versions,
        file_fingerprint: file.file_fingerprint,
    }
}

/// Resolves all required CurseForge file and mod records referenced by `manifest.json`
/// strictly on the panel backend so the CurseForge API key never enters the install container.
pub async fn resolve_manifest(
    key: Option<&str>,
    manifest_bytes: &[u8],
    security: &crate::security::SecurityPolicy,
) -> Result<ResolvedCurseforgeData, anyhow::Error> {
    let (file_ids, mod_ids, pairs) = parse_manifest_ids(manifest_bytes, security)?;
    if file_ids.is_empty() {
        return Ok(ResolvedCurseforgeData::default());
    }

    let key = key.filter(|k| !k.is_empty()).ok_or_else(|| {
        user_error(
            "CurseForge is not available, ask an administrator to configure a CurseForge API key",
            StatusCode::SERVICE_UNAVAILABLE,
        )
    })?;

    let files_fut = async {
        let mut resolved = BTreeMap::new();
        for batch in file_ids.chunks(BATCH_LOOKUP_SIZE) {
            let body = serde_json::json!({ "fileIds": batch });
            let response: Envelope<Vec<BatchFile>> =
                fetch_json(post_request(key, "/v1/mods/files")?.json(&body), PLATFORM).await?;
            for file in response.data {
                let sanitized = sanitize_batch_file(file, security);
                resolved.insert(sanitized.id.to_string(), sanitized);
            }
        }
        Ok::<_, anyhow::Error>(resolved)
    };

    let mods_fut = async {
        let mut resolved = BTreeMap::new();
        for batch in mod_ids.chunks(BATCH_LOOKUP_SIZE) {
            let body = serde_json::json!({ "modIds": batch, "filterPcOnly": false });
            let response: Envelope<Vec<BatchMod>> =
                fetch_json(post_request(key, "/v1/mods")?.json(&body), PLATFORM).await?;
            for m in response.data {
                resolved.insert(
                    m.id.to_string(),
                    ResolvedCfMod {
                        id: m.id,
                        name: m.name,
                        slug: m.slug,
                        class_id: m.class_id,
                    },
                );
            }
        }
        Ok::<_, anyhow::Error>(resolved)
    };

    let (files, mods) = tokio::try_join!(files_fut, mods_fut)?;

    // Fail fast on the panel if any required file could not be resolved by CurseForge.
    for (project_id, file_id) in pairs {
        if !files.contains_key(&file_id.to_string()) {
            let mod_name = mods
                .get(&project_id.to_string())
                .map(|m| m.name.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("project {project_id}"));
            return Err(user_error(
                format!("CurseForge file {file_id} of {mod_name} could not be resolved"),
                StatusCode::UNPROCESSABLE_ENTITY,
            ));
        }
    }

    Ok(ResolvedCurseforgeData { files, mods })
}

/// Checks an API key against CurseForge without touching the stored settings.
pub async fn verify_key(key: &str) -> Result<(), anyhow::Error> {
    let response = CLIENT
        .get(format!("{API}/v1/games/{MINECRAFT_GAME_ID}"))
        .header("x-api-key", api_key_header(key)?)
        .send()
        .await
        .map_err(|err| {
            user_error(
                format!("CurseForge is unreachable: {err}"),
                StatusCode::BAD_GATEWAY,
            )
        })?;

    match response.status() {
        status if status.is_success() => Ok(()),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => Err(user_error(
            "CurseForge rejected the API key",
            StatusCode::BAD_REQUEST,
        )),
        status => Err(user_error(
            format!("CurseForge returned HTTP {status}"),
            StatusCode::BAD_GATEWAY,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_game_versions_are_split_into_loaders_and_releases() {
        let version = map_file(File {
            id: 7,
            mod_id: 1,
            display_name: String::new(),
            file_name: "Pack-1.2.3.zip".into(),
            release_type: 2,
            hashes: Vec::new(),
            file_date: chrono::Utc::now(),
            file_length: 10,
            download_count: 3.0,
            download_url: Some("https://media.forgecdn.net/files/1/2/Pack-1.2.3.zip".into()),
            game_versions: ["1.20.1", "NeoForge", "Forge", "Client", "Server"]
                .map(String::from)
                .to_vec(),
            is_server_pack: None,
        });
        assert_eq!(version.loaders, [Loader::Forge, Loader::Neoforge]);
        assert_eq!(version.game_versions, ["1.20.1"]);
        assert_eq!(version.name, "Pack-1.2.3");
        assert!(matches!(version.release_type, ReleaseType::Beta));
        assert!(version.downloadable);
    }

    #[test]
    fn pack_hosts_include_media_forgecdn() {
        assert!(PACK_HOSTS.contains(&"media.forgecdn.net"));
        let security = crate::security::SecurityPolicy::default();
        assert!(security.allows_url("https://media.forgecdn.net/files/1/2/pack.zip", PACK_HOSTS));
        assert!(security.allows_url("https://edge.forgecdn.net/files/1/2/pack.zip", PACK_HOSTS));
        assert!(security.allows_url(
            "https://mediafilez.forgecdn.net/files/1/2/pack.zip",
            PACK_HOSTS
        ));
    }

    #[test]
    fn api_key_header_validates_and_marks_sensitive() {
        let valid = api_key_header("$2a$10$validKeyValue123").unwrap();
        assert!(valid.is_sensitive());
        assert!(api_key_header("bad\nheader").is_err());
        assert!(api_key_header("bad\r\nheader").is_err());
        assert!(api_key_header("bad\0key").is_err());
    }

    #[test]
    fn ids_must_be_positive_numbers() {
        assert!(parse_id("1234").is_ok());
        assert!(parse_id("0").is_err());
        assert!(parse_id("../1").is_err());
    }

    #[test]
    fn manifest_ids_deduplicate_skip_optional_and_reject_invalid() {
        let raw = br#"{
            "files": [
                {"projectID": 200, "fileID": 20, "required": true},
                {"projectID": 100, "fileID": 10},
                {"projectID": 100, "fileID": 10, "required": true},
                {"projectID": 300, "fileID": 30, "required": false}
            ]
        }"#;
        let security = crate::security::SecurityPolicy::default();
        let (file_ids, mod_ids, pairs) = parse_manifest_ids(raw, &security).unwrap();
        assert_eq!(file_ids, [10, 20]);
        assert_eq!(mod_ids, [100, 200]);
        assert_eq!(pairs, [(200, 20), (100, 10), (100, 10)]);

        assert!(
            parse_manifest_ids(br#"{"files":[{"projectID":0,"fileID":1}]}"#, &security).is_err()
        );
        assert!(
            parse_manifest_ids(br#"{"files":[{"projectID":1,"fileID":-5}]}"#, &security).is_err()
        );
        assert!(parse_manifest_ids(b"not-json", &security).is_err());
        let limited = crate::security::SecurityPolicy {
            panel_max_curseforge_files: 1,
            ..Default::default()
        };
        assert!(parse_manifest_ids(raw, &limited).is_err());
    }

    #[test]
    fn sanitize_batch_file_drops_non_cdn_urls_and_unknown_hashes() {
        let security = crate::security::SecurityPolicy::default();
        let safe = sanitize_batch_file(
            BatchFile {
                id: 42,
                mod_id: 7,
                file_name: "mod.jar".into(),
                hashes: vec![
                    FileHash {
                        algo: 1,
                        value: "  ABCDEF  ".into(),
                    },
                    FileHash {
                        algo: 99,
                        value: "ignored".into(),
                    },
                ],
                download_url: Some("https://edge.forgecdn.net/files/1/2/mod.jar".into()),
                game_versions: vec!["1.21.1".into()],
                file_fingerprint: Some(12345),
            },
            &security,
        );
        assert_eq!(
            safe.download_url.as_deref(),
            Some("https://edge.forgecdn.net/files/1/2/mod.jar")
        );
        assert_eq!(
            safe.hashes,
            vec![FileHash {
                algo: 1,
                value: "abcdef".into(),
            }]
        );

        let evil = sanitize_batch_file(
            BatchFile {
                id: 43,
                mod_id: 7,
                file_name: "evil.jar".into(),
                hashes: vec![],
                download_url: Some("https://attacker.example/evil.jar".into()),
                game_versions: vec![],
                file_fingerprint: None,
            },
            &security,
        );
        assert_eq!(evil.download_url, None);
    }
}
