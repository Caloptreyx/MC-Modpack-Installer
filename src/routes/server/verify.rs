//! `POST /api/client/servers/{server}/modpacks/verify-upload`: verifies a manually uploaded
//! CurseForge jar (or temporary `.modpack-upload-*.tmp` file) inside `mods/` against its
//! expected SHA-1/SHA-256/SHA-512 hash or CurseForge murmur2 fingerprint via Wings.

use super::State;
use utoipa_axum::{router::OpenApiRouter, routes};

mod post {
    use axum::http::StatusCode;
    use garde::Validate;
    use serde::{Deserialize, Serialize};
    use shared::{
        ApiError, GetState,
        models::{
            server::GetServer,
            user::{GetPermissionManager, GetUser},
        },
        response::{ApiResponse, ApiResponseResult},
    };
    use utoipa::ToSchema;

    const MODS_DIRECTORY: &str = "mods";
    const RATE_LIMIT: u64 = 30;
    /// Jars above this size are not hashed to protect Wings from excessive I/O.
    const MAX_HASH_SIZE: u64 = 256 * 1024 * 1024;
    const MAX_FILENAME_BYTES: usize = 255;

    #[derive(ToSchema, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
    #[serde(rename_all = "lowercase")]
    pub enum Algorithm {
        Sha1,
        Sha256,
        Sha512,
        /// CurseForge's murmur2 fingerprint, as a decimal number.
        Curseforge,
    }

    #[derive(ToSchema, Validate, Deserialize)]
    pub struct Payload {
        /// A `.jar` or `.modpack-upload-*.tmp` file directly inside `mods/`.
        #[garde(length(chars, min = 1, max = 255))]
        #[schema(min_length = 1, max_length = 255)]
        file: String,
        #[garde(skip)]
        algorithm: Algorithm,
        /// The expected hash (hex) or CurseForge fingerprint (decimal).
        #[garde(length(chars, min = 1, max = 128))]
        #[schema(min_length = 1, max_length = 128)]
        expected: String,
    }

    #[derive(ToSchema, Serialize)]
    struct Response {
        matches: bool,
        /// Verified SHA-1 digest of the file when `matches` is true (for updating `.modpack-installer.json`).
        sha1: Option<String>,
    }

    /// A single path segment without traversal, separators or control characters.
    pub fn single_segment(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_FILENAME_BYTES
            && name != "."
            && name != ".."
            && !name.contains(['/', '\\'])
            && !name.chars().any(char::is_control)
    }

    /// Restricts verification to `.jar` files and temporary `.modpack-upload-*.tmp` upload files
    /// directly inside `mods/`.
    pub fn valid_upload_file(name: &str) -> bool {
        if !single_segment(name) {
            return false;
        }
        if let Some(rest) = name
            .strip_prefix(".modpack-upload-")
            .and_then(|s| s.strip_suffix(".tmp"))
        {
            return !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        }
        if name.starts_with('.') {
            return false;
        }
        let lower = name.to_ascii_lowercase();
        lower.ends_with(".jar") && lower.len() > ".jar".len()
    }

    /// Validates that `expected` matches the exact format and length required for `algorithm`.
    pub fn valid_expected(algorithm: Algorithm, expected: &str) -> bool {
        let trimmed = expected.trim();
        let hex_len =
            |len: usize| trimmed.len() == len && trimmed.bytes().all(|b| b.is_ascii_hexdigit());
        match algorithm {
            Algorithm::Sha1 => hex_len(40),
            Algorithm::Sha256 => hex_len(64),
            Algorithm::Sha512 => hex_len(128),
            Algorithm::Curseforge => {
                !trimmed.is_empty()
                    && trimmed.bytes().all(|b| b.is_ascii_digit())
                    && trimmed.parse::<u64>().is_ok()
            }
        }
    }

    pub fn within_hash_limit(size: u64) -> bool {
        size <= MAX_HASH_SIZE
    }

    pub fn digest_matches(algorithm: Algorithm, actual: &str, expected: &str) -> bool {
        match algorithm {
            Algorithm::Curseforge => matches!(
                (actual.trim().parse::<u64>(), expected.trim().parse::<u64>()),
                (Ok(actual), Ok(expected)) if actual == expected
            ),
            _ => actual.trim().eq_ignore_ascii_case(expected.trim()),
        }
    }

    #[utoipa::path(post, path = "/", responses(
        (status = OK, body = inline(Response)),
        (status = BAD_REQUEST, body = ApiError),
        (status = UNAUTHORIZED, body = ApiError),
        (status = NOT_FOUND, body = ApiError),
        (status = PAYLOAD_TOO_LARGE, body = ApiError),
        (status = TOO_MANY_REQUESTS, body = ApiError),
    ), params(
        (
            "server" = uuid::Uuid,
            description = "The server ID",
            example = "123e4567-e89b-12d3-a456-426614174000",
        ),
    ), request_body = inline(Payload))]
    pub async fn route(
        state: GetState,
        user: GetUser,
        permissions: GetPermissionManager,
        mut server: GetServer,
        shared::Payload(data): shared::Payload<Payload>,
    ) -> ApiResponseResult {
        permissions.has_server_permission("modpacks.read")?;
        permissions.has_server_permission("files.create")?;
        permissions.has_server_permission("files.update")?;

        state
            .cache
            .ratelimit("modpacks/verify-upload", RATE_LIMIT, 60, user.uuid.to_string())
            .await?;

        if let Err(errors) = shared::utils::validate_data(&data) {
            return ApiResponse::new_serialized(ApiError::new_strings_value(errors))
                .with_status(StatusCode::BAD_REQUEST)
                .ok();
        }
        if !valid_upload_file(&data.file) {
            return ApiResponse::error(
                "the file must be a .jar or .modpack-upload-*.tmp file directly inside mods/",
            )
            .with_status(StatusCode::BAD_REQUEST)
            .ok();
        }
        if !valid_expected(data.algorithm, &data.expected) {
            return ApiResponse::error("expected hash does not match the selected algorithm")
                .with_status(StatusCode::BAD_REQUEST)
                .ok();
        }

        if server.is_ignored(MODS_DIRECTORY, true) {
            return ApiResponse::error("file not found")
                .with_status(StatusCode::NOT_FOUND)
                .ok();
        }

        let path = format!("{MODS_DIRECTORY}/{}", data.file);
        if server.is_ignored(&path, false) {
            return ApiResponse::error("file not found")
                .with_status(StatusCode::NOT_FOUND)
                .ok();
        }

        let ignored = server.0.subuser_ignored_files.clone();
        let client = server
            .node
            .fetch_cached(&state.database)
            .await?
            .api_client(&state.database)
            .await?
            .ignoring(ignored.clone().unwrap_or_default());

        let stat = match client
            .post_servers_server_files_stat(
                server.uuid,
                &wings_api::servers_server_files_stat::post::RequestBody {
                    root: MODS_DIRECTORY.into(),
                    files: vec![data.file.as_str().into()],
                },
            )
            .await
        {
            Ok(response) => response.entries,
            Err(wings_api::client::ApiHttpError::Http(StatusCode::NOT_FOUND, _)) => {
                return ApiResponse::error("file not found")
                    .with_status(StatusCode::NOT_FOUND)
                    .ok();
            }
            Err(err) => return Err(err.into()),
        };

        let Some(entry) = stat
            .into_iter()
            .find(|entry| entry.name == data.file && entry.file && !entry.directory)
        else {
            return ApiResponse::error("file not found")
                .with_status(StatusCode::NOT_FOUND)
                .ok();
        };
        if !within_hash_limit(entry.size) {
            return ApiResponse::error("file is too large to verify")
                .with_status(StatusCode::PAYLOAD_TOO_LARGE)
                .ok();
        }

        let wings_alg = match data.algorithm {
            Algorithm::Sha1 => wings_api::Algorithm::Sha1,
            Algorithm::Sha256 => wings_api::Algorithm::Sha256,
            Algorithm::Sha512 => wings_api::Algorithm::Sha512,
            Algorithm::Curseforge => wings_api::Algorithm::Curseforge,
        };
        let fingerprints = match client
            .get_servers_server_files_fingerprints(
                server.uuid,
                &wings_api::servers_server_files_fingerprints::get::Query {
                    algorithm: Some(wings_alg),
                    files: Some(vec![path.as_str().into()]),
                    ignored: ignored.clone(),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(response) => response.fingerprints,
            Err(wings_api::client::ApiHttpError::Http(StatusCode::NOT_FOUND, _)) => {
                return ApiResponse::error("file not found")
                    .with_status(StatusCode::NOT_FOUND)
                    .ok();
            }
            Err(err) => return Err(err.into()),
        };

        let Some(actual) = fingerprints
            .get(path.as_str())
            .or_else(|| fingerprints.values().next())
        else {
            return ApiResponse::error("file not found")
                .with_status(StatusCode::NOT_FOUND)
                .ok();
        };

        let matches = digest_matches(data.algorithm, actual, &data.expected);
        let sha1 = if matches {
            if data.algorithm == Algorithm::Sha1 {
                Some(actual.trim().to_ascii_lowercase())
            } else {
                client
                    .get_servers_server_files_fingerprints(
                        server.uuid,
                        &wings_api::servers_server_files_fingerprints::get::Query {
                            algorithm: Some(wings_api::Algorithm::Sha1),
                            files: Some(vec![path.as_str().into()]),
                            ignored,
                            ..Default::default()
                        },
                    )
                    .await
                    .ok()
                    .and_then(|res| {
                        res.fingerprints
                            .get(path.as_str())
                            .or_else(|| res.fingerprints.values().next())
                            .map(|value| value.trim().to_ascii_lowercase())
                    })
            }
        } else {
            None
        };

        ApiResponse::new_serialized(Response { matches, sha1 }).ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn filename_validation_accepts_jars_and_upload_temps_only() {
            assert!(valid_upload_file("sodium-fabric-0.6.13.jar"));
            assert!(valid_upload_file("MOD.JAR"));
            assert!(valid_upload_file(".modpack-upload-a1b2c3d4.tmp"));
            assert!(valid_upload_file(".modpack-upload-abc_123-xyz.tmp"));

            for bad in [
                "",
                ".",
                "..",
                "../server.jar",
                "sub/a.jar",
                "a\\b.jar",
                "a\nb.jar",
                ".jar",
                ".hidden.jar",
                "sodium.jar.disabled",
                "server.properties",
                ".modpack-upload-.tmp",
                ".modpack-upload-../x.tmp",
                ".modpack-upload-a b.tmp",
                ".mcmi-upload-1234.tmp",
                &format!("{}.jar", "ä".repeat(130)),
            ] {
                assert!(!valid_upload_file(bad), "{bad:?} should be rejected");
            }
        }

        #[test]
        fn size_and_digest_validation() {
            assert!(within_hash_limit(0));
            assert!(within_hash_limit(MAX_HASH_SIZE));
            assert!(!within_hash_limit(MAX_HASH_SIZE + 1));

            let sha1 = "0123456789abcdef0123456789abcdef01234567";
            let sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
            let sha512 = format!("{sha256}{sha256}");

            assert!(valid_expected(Algorithm::Sha1, sha1));
            assert!(valid_expected(Algorithm::Sha1, &sha1.to_uppercase()));
            assert!(!valid_expected(Algorithm::Sha1, "abcdef"));
            assert!(!valid_expected(Algorithm::Sha1, &sha1.replace('0', "z")));
            assert!(valid_expected(Algorithm::Sha256, sha256));
            assert!(!valid_expected(Algorithm::Sha256, sha1));
            assert!(valid_expected(Algorithm::Sha512, &sha512));
            assert!(!valid_expected(Algorithm::Sha512, sha256));
            assert!(valid_expected(Algorithm::Curseforge, "3123456789"));
            assert!(!valid_expected(Algorithm::Curseforge, "+3123456789"));
            assert!(!valid_expected(Algorithm::Curseforge, "-1"));
            assert!(!valid_expected(Algorithm::Curseforge, "not-a-number"));

            assert!(digest_matches(Algorithm::Sha1, "ABCDEF", " abcdef "));
            assert!(!digest_matches(Algorithm::Sha1, "abcdef", "abcdee"));
            assert!(digest_matches(Algorithm::Curseforge, "3123456789", "3123456789"));
            assert!(!digest_matches(Algorithm::Curseforge, "3123456789", "3123456788"));
            assert!(!digest_matches(Algorithm::Curseforge, "3123456789", "nan"));
        }
    }
}

pub fn router(state: &State) -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .routes(routes!(post::route))
        .with_state(state.clone())
}
