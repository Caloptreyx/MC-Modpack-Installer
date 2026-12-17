//! Minimal, bounded ZIP manifest reader for extracting `manifest.json` (CurseForge)
//! or `modrinth.index.json` (Modrinth) on the panel backend without loading full
//! modpack archives into memory.
//!
//! Supports both local seekable streams (uploaded `.zip`/`.mrpack` files fetched from
//! Wings into a tempfile) and remote HTTPS archives via HTTP `Range` requests with a
//! bounded full-stream fallback when the CDN ignores `Range`.

use crate::{providers::user_error, security::SecurityPolicy};
use axum::http::StatusCode;
use flate2::read::DeflateDecoder;
use futures_util::StreamExt;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const CD_ENTRY_SIG: u32 = 0x0201_4b50;
const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;

const MAX_EOCD_SCAN: u64 = 65_557;
fn archive_client(policy: &SecurityPolicy) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .user_agent(concat!(
            "Caloptreyx/MC-Modpack-Installer/",
            env!("CARGO_PKG_VERSION"),
            " (Calagopus extension dev.caloptreyx.modpacks)"
        ))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(policy.panel_connect_timeout_seconds))
        .read_timeout(Duration::from_secs(policy.panel_read_timeout_seconds))
        .timeout(Duration::from_secs(policy.panel_request_timeout_seconds))
        .danger_accept_invalid_certs(!policy.verify_tls)
        .build()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestLookup {
    /// Catalog CurseForge install: require `manifest.json`.
    CurseforgeOnly,
    /// Custom uploaded archive: prefer `modrinth.index.json`, otherwise `manifest.json`.
    UploadAuto,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExtractedManifest {
    Modrinth,
    Curseforge(Vec<u8>),
}

#[derive(Debug, Clone)]
struct ZipCentralEntry {
    name: String,
    method: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(buf: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(offset..offset + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

struct CentralDirRange {
    offset: u64,
    size: u64,
}

/// Locates the central directory offset/size from a tail slice ending at `file_size`.
/// If ZIP64 is used and the ZIP64 EOCD falls before `tail`, returns `Err` only when
/// `zip64_reader` fails to fetch those 56 bytes.
fn locate_central_directory<F>(
    tail: &[u8],
    tail_offset: u64,
    file_size: u64,
    policy: &SecurityPolicy,
    mut read_exact_at: F,
) -> Result<CentralDirRange, anyhow::Error>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>, anyhow::Error>,
{
    if tail.len() < 22 {
        return Err(user_error(
            "modpack archive is not a valid ZIP file",
            StatusCode::BAD_REQUEST,
        ));
    }

    let mut eocd_pos = None;
    for i in (0..=tail.len() - 22).rev() {
        if read_u32_le(tail, i) == Some(EOCD_SIG) {
            // Confirm the comment length matches the remaining tail bytes to avoid false positives.
            let comment_len = read_u16_le(tail, i + 20).unwrap_or(0) as usize;
            if i + 22 + comment_len == tail.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd_pos = eocd_pos.ok_or_else(|| {
        user_error(
            "modpack archive is not a valid ZIP file",
            StatusCode::BAD_REQUEST,
        )
    })?;

    let mut cd_size = read_u32_le(tail, eocd_pos + 12).unwrap_or(0) as u64;
    let mut cd_offset = read_u32_le(tail, eocd_pos + 16).unwrap_or(0) as u64;

    if (cd_size == u32::MAX as u64 || cd_offset == u32::MAX as u64) && eocd_pos >= 20 {
        let locator_pos = eocd_pos - 20;
        if read_u32_le(tail, locator_pos) == Some(ZIP64_LOCATOR_SIG) {
            let zip64_eocd_offset = read_u64_le(tail, locator_pos + 8)
                .ok_or_else(|| user_error("corrupt ZIP64 locator", StatusCode::BAD_REQUEST))?;
            let zip64_bytes = if zip64_eocd_offset >= tail_offset
                && zip64_eocd_offset.saturating_add(56) <= file_size
            {
                let rel = (zip64_eocd_offset - tail_offset) as usize;
                tail[rel..rel + 56].to_vec()
            } else {
                read_exact_at(zip64_eocd_offset, 56)?
            };
            if zip64_bytes.len() < 56 || read_u32_le(&zip64_bytes, 0) != Some(ZIP64_EOCD_SIG) {
                return Err(user_error(
                    "corrupt ZIP64 central directory",
                    StatusCode::BAD_REQUEST,
                ));
            }
            cd_size = read_u64_le(&zip64_bytes, 40).unwrap_or(0);
            cd_offset = read_u64_le(&zip64_bytes, 48).unwrap_or(0);
        }
    }

    if cd_size == 0
        || cd_size > policy.panel_max_central_directory_bytes
        || cd_offset
            .checked_add(cd_size)
            .is_none_or(|end| end > file_size)
    {
        return Err(user_error(
            "could not read the ZIP central directory",
            StatusCode::BAD_REQUEST,
        ));
    }

    Ok(CentralDirRange {
        offset: cd_offset,
        size: cd_size,
    })
}

fn find_manifest_entry(cd: &[u8], mode: ManifestLookup) -> Option<ZipCentralEntry> {
    let mut cursor = 0usize;
    let mut fallback: Option<ZipCentralEntry> = None;

    while cursor + 46 <= cd.len() {
        if read_u32_le(cd, cursor) != Some(CD_ENTRY_SIG) {
            break;
        }
        let method = read_u16_le(cd, cursor + 10)?;
        let mut compressed_size = read_u32_le(cd, cursor + 20)? as u64;
        let mut uncompressed_size = read_u32_le(cd, cursor + 24)? as u64;
        let name_len = read_u16_le(cd, cursor + 28)? as usize;
        let extra_len = read_u16_le(cd, cursor + 30)? as usize;
        let comment_len = read_u16_le(cd, cursor + 32)? as usize;
        let mut local_header_offset = read_u32_le(cd, cursor + 42)? as u64;

        let name_start = cursor + 46;
        let name_end = name_start.checked_add(name_len)?;
        if name_end > cd.len() {
            break;
        }
        let extra_end = name_end.checked_add(extra_len)?;
        if extra_end > cd.len() {
            break;
        }
        let next = extra_end.checked_add(comment_len)?;

        if let Ok(name) = std::str::from_utf8(&cd[name_start..name_end]) {
            let wanted = match mode {
                ManifestLookup::CurseforgeOnly => name == "manifest.json",
                ManifestLookup::UploadAuto => {
                    name == "modrinth.index.json" || name == "manifest.json"
                }
            };
            if wanted {
                if compressed_size == u32::MAX as u64
                    || uncompressed_size == u32::MAX as u64
                    || local_header_offset == u32::MAX as u64
                {
                    let mut ex = name_end;
                    while ex + 4 <= extra_end {
                        let header_id = read_u16_le(cd, ex).unwrap_or(0);
                        let data_size = read_u16_le(cd, ex + 2).unwrap_or(0) as usize;
                        ex += 4;
                        let field_end = ex.saturating_add(data_size).min(extra_end);
                        if header_id == 0x0001 {
                            let mut pos = ex;
                            if uncompressed_size == u32::MAX as u64 && pos + 8 <= field_end {
                                uncompressed_size =
                                    read_u64_le(cd, pos).unwrap_or(uncompressed_size);
                                pos += 8;
                            }
                            if compressed_size == u32::MAX as u64 && pos + 8 <= field_end {
                                compressed_size = read_u64_le(cd, pos).unwrap_or(compressed_size);
                                pos += 8;
                            }
                            if local_header_offset == u32::MAX as u64 && pos + 8 <= field_end {
                                local_header_offset =
                                    read_u64_le(cd, pos).unwrap_or(local_header_offset);
                            }
                            break;
                        }
                        ex = field_end;
                    }
                }

                let entry = ZipCentralEntry {
                    name: name.to_string(),
                    method,
                    compressed_size,
                    uncompressed_size,
                    local_header_offset,
                };
                if mode == ManifestLookup::UploadAuto && name == "modrinth.index.json" {
                    return Some(entry);
                }
                fallback = Some(entry);
            }
        }

        cursor = next;
    }

    fallback
}

fn decompress_entry(
    method: u16,
    compressed: &[u8],
    policy: &SecurityPolicy,
) -> Result<Vec<u8>, anyhow::Error> {
    match method {
        0 => {
            if compressed.len() as u64 > policy.panel_max_manifest_bytes {
                return Err(user_error(
                    "modpack manifest exceeds maximum allowed size",
                    StatusCode::BAD_REQUEST,
                ));
            }
            Ok(compressed.to_vec())
        }
        8 => {
            let mut decoder = DeflateDecoder::new(Cursor::new(compressed))
                .take(policy.panel_max_manifest_bytes + 1);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).map_err(|_| {
                user_error(
                    "could not decompress modpack manifest",
                    StatusCode::BAD_REQUEST,
                )
            })?;
            if out.len() as u64 > policy.panel_max_manifest_bytes {
                return Err(user_error(
                    "modpack manifest exceeds maximum allowed size",
                    StatusCode::BAD_REQUEST,
                ));
            }
            Ok(out)
        }
        other => Err(user_error(
            format!("unsupported ZIP compression method ({other})"),
            StatusCode::BAD_REQUEST,
        )),
    }
}

fn validate_entry_bounds(
    entry: &ZipCentralEntry,
    file_size: u64,
    policy: &SecurityPolicy,
) -> Result<(), anyhow::Error> {
    if entry.uncompressed_size > policy.panel_max_manifest_bytes
        || entry.compressed_size > policy.panel_max_manifest_bytes
    {
        return Err(user_error(
            "modpack manifest exceeds maximum allowed size",
            StatusCode::BAD_REQUEST,
        ));
    }
    if entry
        .local_header_offset
        .checked_add(30)
        .is_none_or(|end| end > file_size)
    {
        return Err(user_error(
            "corrupt ZIP entry header",
            StatusCode::BAD_REQUEST,
        ));
    }
    Ok(())
}

/// Extracts `manifest.json` (or detects `modrinth.index.json`) from a local seekable ZIP reader.
pub fn extract_manifest_from_reader<R: Read + Seek>(
    reader: &mut R,
    file_size: u64,
    mode: ManifestLookup,
    policy: &SecurityPolicy,
) -> Result<ExtractedManifest, anyhow::Error> {
    let tail_size = file_size.min(MAX_EOCD_SCAN) as usize;
    if tail_size < 22 {
        return Err(user_error(
            "modpack archive is not a valid ZIP file",
            StatusCode::BAD_REQUEST,
        ));
    }
    let tail_offset = file_size - tail_size as u64;
    reader.seek(SeekFrom::Start(tail_offset))?;
    let mut tail = vec![0u8; tail_size];
    reader.read_exact(&mut tail)?;

    let cd_range = locate_central_directory(&tail, tail_offset, file_size, policy, |off, len| {
        if off
            .checked_add(len as u64)
            .is_none_or(|end| end > file_size)
        {
            return Err(user_error("corrupt ZIP64 header", StatusCode::BAD_REQUEST));
        }
        reader.seek(SeekFrom::Start(off))?;
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        Ok(buf)
    })?;

    let cd = if cd_range.offset >= tail_offset && cd_range.offset + cd_range.size <= file_size {
        let rel = (cd_range.offset - tail_offset) as usize;
        tail[rel..rel + cd_range.size as usize].to_vec()
    } else {
        reader.seek(SeekFrom::Start(cd_range.offset))?;
        let mut buf = vec![0u8; cd_range.size as usize];
        reader.read_exact(&mut buf)?;
        buf
    };

    let Some(entry) = find_manifest_entry(&cd, mode) else {
        return Err(match mode {
            ManifestLookup::CurseforgeOnly => user_error(
                "the modpack archive has no manifest.json",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            ManifestLookup::UploadAuto => user_error(
                "uploaded archive is neither a Modrinth (.mrpack) nor a CurseForge (.zip) modpack",
                StatusCode::BAD_REQUEST,
            ),
        });
    };

    if mode == ManifestLookup::UploadAuto && entry.name == "modrinth.index.json" {
        return Ok(ExtractedManifest::Modrinth);
    }

    validate_entry_bounds(&entry, file_size, policy)?;

    reader.seek(SeekFrom::Start(entry.local_header_offset))?;
    let mut local_header = [0u8; 30];
    reader.read_exact(&mut local_header)?;
    if read_u32_le(&local_header, 0) != Some(LOCAL_HEADER_SIG) {
        return Err(user_error(
            "corrupt ZIP entry header",
            StatusCode::BAD_REQUEST,
        ));
    }
    let local_name_len = read_u16_le(&local_header, 26).unwrap_or(0) as u64;
    let local_extra_len = read_u16_le(&local_header, 28).unwrap_or(0) as u64;
    let data_start = entry
        .local_header_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(local_name_len))
        .and_then(|v| v.checked_add(local_extra_len))
        .ok_or_else(|| user_error("corrupt ZIP entry header", StatusCode::BAD_REQUEST))?;
    if data_start
        .checked_add(entry.compressed_size)
        .is_none_or(|end| end > file_size)
    {
        return Err(user_error(
            "corrupt ZIP entry bounds",
            StatusCode::BAD_REQUEST,
        ));
    }

    reader.seek(SeekFrom::Start(data_start))?;
    let mut compressed = vec![0u8; entry.compressed_size as usize];
    reader.read_exact(&mut compressed)?;

    let bytes = decompress_entry(entry.method, &compressed, policy)?;
    Ok(ExtractedManifest::Curseforge(bytes))
}

/// Sends an archive GET request, applying the administrator's URL, TLS, timeout and
/// redirect policy. Never sends the platform API key.
async fn get_allowed(
    url: &str,
    allowed_hosts: &[&str],
    range: Option<&str>,
    policy: &SecurityPolicy,
) -> Result<(String, reqwest::Response), anyhow::Error> {
    let mut current = url.to_string();
    let client = archive_client(policy)?;
    for _ in 0..=policy.panel_max_redirects {
        if !policy.allows_url(&current, allowed_hosts) {
            return Err(user_error(
                "modpack archive URL host is not allowed",
                StatusCode::BAD_GATEWAY,
            ));
        }
        let mut req = client.get(&current);
        if let Some(r) = range {
            req = req.header("Range", r);
        }
        let response = req.send().await.map_err(|err| {
            user_error(
                format!("failed to fetch modpack archive: {err}"),
                StatusCode::BAD_GATEWAY,
            )
        })?;
        let status = response.status();
        if status.is_redirection() {
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(user_error(
                    "modpack CDN returned a redirect without Location",
                    StatusCode::BAD_GATEWAY,
                ));
            };
            let next = url::Url::parse(&current)
                .and_then(|base| base.join(location))
                .map_err(|_| {
                    user_error(
                        "modpack CDN returned an invalid redirect URL",
                        StatusCode::BAD_GATEWAY,
                    )
                })?;
            current = next.to_string();
            continue;
        }
        return Ok((current, response));
    }
    Err(user_error(
        "too many redirects while fetching modpack archive",
        StatusCode::BAD_GATEWAY,
    ))
}

/// Parses `Content-Range: bytes <start>-<end>/<total>` returning `(start, end, total)`.
fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (span, total_str) = rest.split_once('/')?;
    let (start_str, end_str) = span.split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    let total: u64 = total_str.trim().parse().ok()?;
    if start > end || end >= total {
        return None;
    }
    Some((start, end, total))
}

async fn fetch_range_exact(
    url: &str,
    allowed_hosts: &[&str],
    offset: u64,
    len: usize,
    policy: &SecurityPolicy,
) -> Result<Vec<u8>, anyhow::Error> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let end = offset
        .checked_add(len as u64 - 1)
        .ok_or_else(|| user_error("invalid ZIP range", StatusCode::BAD_REQUEST))?;
    let range = format!("bytes={offset}-{end}");
    let (_, response) = get_allowed(url, allowed_hosts, Some(&range), policy).await?;
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(user_error(
            format!(
                "modpack CDN returned HTTP {} for byte range",
                response.status()
            ),
            StatusCode::BAD_GATEWAY,
        ));
    }
    let mut bytes = Vec::with_capacity(len);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| {
            user_error(
                format!("failed to read modpack archive range: {err}"),
                StatusCode::BAD_GATEWAY,
            )
        })?;
        if bytes.len() + chunk.len() > len + 1024 {
            return Err(user_error(
                "modpack CDN returned more bytes than requested",
                StatusCode::BAD_GATEWAY,
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() < len {
        return Err(user_error(
            "modpack CDN returned a truncated byte range",
            StatusCode::BAD_GATEWAY,
        ));
    }
    bytes.truncate(len);
    Ok(bytes)
}

pub async fn read_bounded_stream_to_tempfile(
    response: reqwest::Response,
    policy: &SecurityPolicy,
) -> Result<(std::fs::File, u64), anyhow::Error> {
    let std_file = tempfile::tempfile()?;
    let mut file = tokio::fs::File::from_std(std_file);
    let mut stream = response.bytes_stream();
    let mut total: u64 = 0;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| {
            user_error(
                format!("failed to read modpack archive: {err}"),
                StatusCode::BAD_GATEWAY,
            )
        })?;
        total = total.saturating_add(chunk.len() as u64);
        if total > policy.panel_max_archive_bytes {
            return Err(user_error(
                "modpack archive exceeds maximum supported size",
                StatusCode::PAYLOAD_TOO_LARGE,
            ));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok((file.into_std().await, total))
}

/// Fetches only `manifest.json` from a CurseForge modpack archive on `allowed_hosts`.
/// Uses HTTP `Range` requests when supported (reading ~50 KiB even for large packs),
/// and falls back to streaming the archive into a bounded tempfile otherwise.
pub async fn fetch_remote_curseforge_manifest(
    url: &str,
    allowed_hosts: &[&str],
    policy: &SecurityPolicy,
) -> Result<Vec<u8>, anyhow::Error> {
    let tail_range = format!("bytes=-{MAX_EOCD_SCAN}");
    let (resolved_url, response) =
        get_allowed(url, allowed_hosts, Some(&tail_range), policy).await?;

    if response.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        let content_range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);

        if let Some((tail_offset, tail_end, file_size)) = content_range {
            let expected_tail_len = (tail_end - tail_offset + 1) as usize;
            if expected_tail_len <= MAX_EOCD_SCAN as usize + 1024 {
                let mut tail = Vec::with_capacity(expected_tail_len);
                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|err| {
                        user_error(
                            format!("failed to read modpack archive tail: {err}"),
                            StatusCode::BAD_GATEWAY,
                        )
                    })?;
                    if tail.len() + chunk.len() > MAX_EOCD_SCAN as usize + 1024 {
                        return Err(user_error(
                            "modpack CDN returned an oversized range response",
                            StatusCode::BAD_GATEWAY,
                        ));
                    }
                    tail.extend_from_slice(&chunk);
                }

                // First try resolving EOCD purely within tail (and detect if we need an extra ZIP64 fetch).
                let mut needed_zip64: Option<u64> = None;
                let cd_range = match locate_central_directory(
                    &tail,
                    tail_offset,
                    file_size,
                    policy,
                    |off, _| {
                        needed_zip64 = Some(off);
                        Err(anyhow::anyhow!("need zip64 range"))
                    },
                ) {
                    Ok(range) => range,
                    Err(_) if needed_zip64.is_some() => {
                        let z64_off = needed_zip64.unwrap();
                        let z64_bytes =
                            fetch_range_exact(&resolved_url, allowed_hosts, z64_off, 56, policy)
                                .await?;
                        locate_central_directory(&tail, tail_offset, file_size, policy, |_, _| {
                            Ok(z64_bytes.clone())
                        })?
                    }
                    Err(err) => return Err(err),
                };

                let cd = if cd_range.offset >= tail_offset
                    && cd_range.offset + cd_range.size <= tail_offset + tail.len() as u64
                {
                    let rel = (cd_range.offset - tail_offset) as usize;
                    tail[rel..rel + cd_range.size as usize].to_vec()
                } else {
                    fetch_range_exact(
                        &resolved_url,
                        allowed_hosts,
                        cd_range.offset,
                        cd_range.size as usize,
                        policy,
                    )
                    .await?
                };

                let entry =
                    find_manifest_entry(&cd, ManifestLookup::CurseforgeOnly).ok_or_else(|| {
                        user_error(
                            "the modpack archive has no manifest.json",
                            StatusCode::UNPROCESSABLE_ENTITY,
                        )
                    })?;
                validate_entry_bounds(&entry, file_size, policy)?;

                // Fetch local header (30 bytes) + name + extra + compressed payload.
                // Read header first (or header + slack) to get exact data_start.
                let local_header = fetch_range_exact(
                    &resolved_url,
                    allowed_hosts,
                    entry.local_header_offset,
                    30,
                    policy,
                )
                .await?;
                if read_u32_le(&local_header, 0) != Some(LOCAL_HEADER_SIG) {
                    return Err(user_error(
                        "corrupt ZIP entry header",
                        StatusCode::BAD_REQUEST,
                    ));
                }
                let local_name_len = read_u16_le(&local_header, 26).unwrap_or(0) as u64;
                let local_extra_len = read_u16_le(&local_header, 28).unwrap_or(0) as u64;
                let data_start = entry
                    .local_header_offset
                    .checked_add(30)
                    .and_then(|v| v.checked_add(local_name_len))
                    .and_then(|v| v.checked_add(local_extra_len))
                    .ok_or_else(|| {
                        user_error("corrupt ZIP entry header", StatusCode::BAD_REQUEST)
                    })?;
                if data_start
                    .checked_add(entry.compressed_size)
                    .is_none_or(|end| end > file_size)
                {
                    return Err(user_error(
                        "corrupt ZIP entry bounds",
                        StatusCode::BAD_REQUEST,
                    ));
                }

                let compressed = fetch_range_exact(
                    &resolved_url,
                    allowed_hosts,
                    data_start,
                    entry.compressed_size as usize,
                    policy,
                )
                .await?;
                return decompress_entry(entry.method, &compressed, policy);
            }
        }
    }

    // Fallback: if the server returned 200 OK (ignored Range), stream that response directly;
    // otherwise (e.g. 416 Range Not Satisfiable on a tiny zip), make a plain GET without Range.
    let response = if response.status().is_success() {
        response
    } else {
        let (_, plain) = get_allowed(&resolved_url, allowed_hosts, None, policy).await?;
        if !plain.status().is_success() {
            return Err(user_error(
                format!("modpack CDN returned HTTP {}", plain.status()),
                StatusCode::BAD_GATEWAY,
            ));
        }
        plain
    };

    let (mut file, total) = read_bounded_stream_to_tempfile(response, policy).await?;
    let policy = policy.clone();
    let extracted = tokio::task::spawn_blocking(move || {
        extract_manifest_from_reader(&mut file, total, ManifestLookup::CurseforgeOnly, &policy)
    })
    .await??;

    match extracted {
        ExtractedManifest::Curseforge(bytes) => Ok(bytes),
        ExtractedManifest::Modrinth => unreachable!("CurseforgeOnly never returns Modrinth"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write;

    /// Builds a minimal valid ZIP archive with the given `(name, data, compress)` entries.
    fn make_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for (name, data, compress) in entries {
            let local_offset = out.len() as u32;
            let (method, payload): (u16, Vec<u8>) = if *compress {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, data.to_vec())
            };
            let name_bytes = name.as_bytes();
            let comp_len = payload.len() as u32;
            let uncomp_len = data.len() as u32;

            // Local file header
            out.extend_from_slice(&LOCAL_HEADER_SIG.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32 (not checked by extractor)
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&uncomp_len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&payload);

            // Central directory header
            cd.extend_from_slice(&CD_ENTRY_SIG.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&0u16.to_le_bytes()); // flags
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
            cd.extend_from_slice(&0u16.to_le_bytes()); // mod date
            cd.extend_from_slice(&0u32.to_le_bytes()); // crc32
            cd.extend_from_slice(&comp_len.to_le_bytes());
            cd.extend_from_slice(&uncomp_len.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
            cd.extend_from_slice(&0u32.to_le_bytes()); // external attr
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // End of central directory
        out.extend_from_slice(&EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn extracts_stored_and_deflated_curseforge_manifests() {
        let manifest = br#"{"name":"TestPack","files":[{"projectID":1,"fileID":2}]}"#;
        for compress in [false, true] {
            let archive = make_zip(&[
                ("overrides/config/a.toml", b"hello=1", compress),
                ("manifest.json", manifest, compress),
            ]);
            let len = archive.len() as u64;
            let mut cursor = Cursor::new(archive);
            let extracted = extract_manifest_from_reader(
                &mut cursor,
                len,
                ManifestLookup::CurseforgeOnly,
                &SecurityPolicy::default(),
            )
            .unwrap();
            assert_eq!(extracted, ExtractedManifest::Curseforge(manifest.to_vec()));
        }
    }

    #[test]
    fn upload_auto_prefers_modrinth_and_rejects_unknown_zips() {
        let mrpack = make_zip(&[
            ("modrinth.index.json", br#"{"game":"minecraft"}"#, true),
            ("manifest.json", br#"{"files":[]}"#, true),
        ]);
        let len = mrpack.len() as u64;
        let extracted = extract_manifest_from_reader(
            &mut Cursor::new(mrpack),
            len,
            ManifestLookup::UploadAuto,
            &SecurityPolicy::default(),
        )
        .unwrap();
        assert_eq!(extracted, ExtractedManifest::Modrinth);

        let unknown = make_zip(&[("readme.txt", b"hello", false)]);
        let len = unknown.len() as u64;
        assert!(
            extract_manifest_from_reader(
                &mut Cursor::new(unknown),
                len,
                ManifestLookup::UploadAuto,
                &SecurityPolicy::default(),
            )
            .is_err()
        );
    }

    #[test]
    fn configured_manifest_and_directory_limits_are_enforced() {
        let archive = make_zip(&[("manifest.json", b"0123456789", true)]);
        let size = archive.len() as u64;
        let mut policy = SecurityPolicy {
            panel_max_manifest_bytes: 5,
            ..Default::default()
        };
        assert!(
            extract_manifest_from_reader(
                &mut Cursor::new(&archive),
                size,
                ManifestLookup::CurseforgeOnly,
                &policy,
            )
            .is_err()
        );
        policy.panel_max_manifest_bytes = 100;
        assert!(
            extract_manifest_from_reader(
                &mut Cursor::new(&archive),
                size,
                ManifestLookup::CurseforgeOnly,
                &policy,
            )
            .is_ok()
        );
        policy.panel_max_central_directory_bytes = 1;
        assert!(
            extract_manifest_from_reader(
                &mut Cursor::new(&archive),
                size,
                ManifestLookup::CurseforgeOnly,
                &policy,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_invalid_zip_and_parses_content_range() {
        assert!(
            extract_manifest_from_reader(
                &mut Cursor::new(b"not a zip at all"),
                16,
                ManifestLookup::UploadAuto,
                &SecurityPolicy::default(),
            )
            .is_err()
        );
        assert_eq!(
            parse_content_range("bytes 0-65556/100000"),
            Some((0, 65556, 100000))
        );
        assert_eq!(parse_content_range("bytes 10-5/100"), None);
        assert_eq!(parse_content_range("bytes 0-100/100"), None);
    }
}
