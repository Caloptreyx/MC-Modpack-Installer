use super::State;
use utoipa_axum::{router::OpenApiRouter, routes};

mod post {
    use crate::{
        install::{InstallMode, ScriptOptions, ScriptSource, UPLOAD_ARCHIVE},
        providers::{Client, ModpackSource, Provider},
        zip_manifest::{
            ExtractedManifest, ManifestLookup, extract_manifest_from_reader,
            fetch_remote_curseforge_manifest, read_bounded_stream_to_tempfile,
        },
    };
    use axum::http::StatusCode;
    use compact_str::ToCompactString;
    use garde::Validate;
    use serde::{Deserialize, Serialize};
    use shared::{
        ApiError, GetState,
        jwt::BasePayload,
        models::{
            ByUuid, UpdatableModel,
            server::{
                GetServer, GetServerActivityLogger, Server, ServerStatus, UpdateServerOptions,
            },
            user::{GetPermissionManager, GetUser},
        },
        response::{ApiResponse, ApiResponseResult},
    };
    use utoipa::ToSchema;

    /// Only active transitional operations block starting a new install; a server
    /// stuck in `InstallFailed` (or `BackupRestoreFailed`) must be allowed to retry.
    fn is_busy_status(status: Option<ServerStatus>) -> bool {
        matches!(
            status,
            Some(ServerStatus::Installing | ServerStatus::RestoringBackup)
        )
    }

    /// Core permissions an install needs besides `modpacks.install`, matching the core routes: the
    /// extension's permission never stands in for a core one. Both modes run the server's install
    /// container, which core's Reinstall guards. Keeping worlds still overwrites and deletes the
    /// previous modpack's files, which core's file routes guard. Custom uploads also require
    /// `files.create` regardless of mode.
    fn core_permissions(source: ModpackSource, mode: InstallMode) -> Vec<&'static str> {
        let mut permissions = vec!["settings.install"];
        if mode == InstallMode::Replace {
            permissions.extend(["files.create", "files.delete"]);
        } else if source == ModpackSource::Upload {
            permissions.push("files.create");
        }
        permissions
    }

    #[derive(ToSchema, Validate, Deserialize)]
    pub struct Payload {
        /// Platform (`modrinth` or `curseforge`) or `upload` for a custom archive.
        /// Also accepted as `source`.
        #[serde(alias = "source")]
        #[garde(skip)]
        pub provider: ModpackSource,
        #[garde(length(chars, min = 1, max = 64))]
        #[schema(min_length = 1, max_length = 64)]
        pub project_id: Option<String>,
        #[garde(length(chars, min = 1, max = 64))]
        #[schema(min_length = 1, max_length = 64)]
        pub version_id: Option<String>,
        /// Optional display name for uploaded archives (defaults to manifest name).
        #[garde(length(chars, min = 1, max = 128))]
        #[schema(min_length = 1, max_length = 128)]
        pub pack_name: Option<String>,
        /// Optional version label for uploaded archives (defaults to manifest version).
        #[garde(length(chars, min = 1, max = 64))]
        #[schema(min_length = 1, max_length = 64)]
        pub version_name: Option<String>,
        #[garde(skip)]
        pub mode: InstallMode,
        /// Writes `eula=true` to eula.txt.
        #[garde(skip)]
        #[serde(default)]
        pub accept_eula: bool,
        /// Switches the server to this docker image of its egg before installing.
        #[garde(length(chars, min = 2, max = 255))]
        #[schema(min_length = 2, max_length = 255)]
        pub docker_image: Option<String>,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub enum ValidatedInstallTarget {
        Platform {
            provider: Provider,
            project_id: String,
            version_id: String,
        },
        Upload {
            pack_name: String,
            version_name: String,
        },
    }

    fn sanitize_display_field(raw: Option<&str>, field_name: &str) -> Result<String, String> {
        let Some(value) = raw else {
            return Ok(String::new());
        };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(format!("{field_name} must not be blank"));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(format!("{field_name} must not contain control characters"));
        }
        Ok(trimmed.to_string())
    }

    /// Validates source-specific fields on an install payload.
    pub fn validate_install_request(data: &Payload) -> Result<ValidatedInstallTarget, String> {
        match data.provider {
            ModpackSource::Modrinth | ModpackSource::Curseforge => {
                let provider = data.provider.as_provider().expect("non-upload provider");
                let project_id = data
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "project_id is required for platform installs".to_string())?;
                let version_id = data
                    .version_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "version_id is required for platform installs".to_string())?;
                if project_id.chars().any(char::is_control)
                    || version_id.chars().any(char::is_control)
                {
                    return Err(
                        "project_id and version_id must not contain control characters".to_string(),
                    );
                }
                Ok(ValidatedInstallTarget::Platform {
                    provider,
                    project_id: project_id.to_string(),
                    version_id: version_id.to_string(),
                })
            }
            ModpackSource::Upload => {
                let pack_name = sanitize_display_field(data.pack_name.as_deref(), "pack_name")?;
                let version_name =
                    sanitize_display_field(data.version_name.as_deref(), "version_name")?;
                Ok(ValidatedInstallTarget::Upload {
                    pack_name,
                    version_name,
                })
            }
        }
    }

    #[derive(ToSchema, Serialize)]
    struct Response {}

    #[utoipa::path(post, path = "/", responses(
        (status = ACCEPTED, body = inline(Response)),
        (status = BAD_REQUEST, body = ApiError),
        (status = UNAUTHORIZED, body = ApiError),
        (status = FORBIDDEN, body = ApiError),
        (status = NOT_FOUND, body = ApiError),
        (status = CONFLICT, body = ApiError),
        (status = EXPECTATION_FAILED, body = ApiError),
        (status = UNPROCESSABLE_ENTITY, body = ApiError),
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
        activity_logger: GetServerActivityLogger,
        shared::Payload(data): shared::Payload<Payload>,
    ) -> ApiResponseResult {
        permissions.has_server_permission("modpacks.install")?;
        for permission in core_permissions(data.provider, data.mode) {
            permissions.has_server_permission(permission)?;
        }

        state
            .cache
            .ratelimit("modpacks/install", 5, 60, user.uuid.to_string())
            .await?;

        if let Err(errors) = shared::utils::validate_data(&data) {
            return ApiResponse::new_serialized(ApiError::new_strings_value(errors))
                .with_status(StatusCode::BAD_REQUEST)
                .ok();
        }

        let target = match validate_install_request(&data) {
            Ok(target) => target,
            Err(message) => {
                return ApiResponse::error(message)
                    .with_status(StatusCode::BAD_REQUEST)
                    .ok();
            }
        };

        if is_busy_status(server.status) {
            return ApiResponse::error("the server is already installing or restoring a backup")
                .with_status(StatusCode::CONFLICT)
                .ok();
        }

        let settings = crate::settings::load(&state).await?;
        if data.mode == InstallMode::Wipe && !settings.allow_clean_install {
            return ApiResponse::error("clean installs have been disabled by an administrator")
                .with_status(StatusCode::FORBIDDEN)
                .ok();
        }

        let (script, log_project_id, log_version_id, log_name, log_version) = match target {
            ValidatedInstallTarget::Platform {
                provider,
                project_id,
                version_id,
            } => {
                if settings.is_project_blocked(provider, &project_id, "") {
                    return ApiResponse::error("this modpack has been blocked by an administrator")
                        .with_status(StatusCode::FORBIDDEN)
                        .ok();
                }

                let client = Client::new(&settings, provider)?;
                let project = client.project(&state, &project_id).await?;
                if settings.is_project_blocked(provider, &project.id, &project.slug) {
                    return ApiResponse::error("this modpack has been blocked by an administrator")
                        .with_status(StatusCode::FORBIDDEN)
                        .ok();
                }

                let pack = client
                    .pack_file(&project, &version_id, &settings.security)
                    .await?;
                let curseforge_resolved = if provider == Provider::Curseforge {
                    let manifest_bytes = fetch_remote_curseforge_manifest(
                        &pack.url,
                        crate::providers::curseforge::PACK_HOSTS,
                        &settings.security,
                    )
                    .await?;
                    Some(
                        client
                            .resolve_curseforge_manifest(&manifest_bytes, &settings.security)
                            .await?,
                    )
                } else {
                    None
                };
                let script = crate::install::script(ScriptOptions {
                    security: &settings.security,
                    source: ScriptSource::Platform {
                        provider,
                        project: &project,
                        version_id: &version_id,
                        pack: &pack,
                    },
                    mode: data.mode,
                    accept_eula: data.accept_eula,
                    curseforge_resolved: curseforge_resolved.as_ref(),
                    excluded_mods: &settings.excluded_mods,
                    image: &settings.installer_image,
                })?;
                (
                    script,
                    project.id,
                    version_id,
                    project.name,
                    pack.version_name,
                )
            }
            ValidatedInstallTarget::Upload {
                pack_name,
                version_name,
            } => {
                if server.is_ignored(UPLOAD_ARCHIVE, false) {
                    return ApiResponse::error("uploaded modpack archive not found in server root")
                        .with_status(StatusCode::BAD_REQUEST)
                        .ok();
                }

                let ignored = server.0.subuser_ignored_files.clone();
                let node = server.node.fetch_cached(&state.database).await?;
                let wings = node
                    .api_client(&state.database)
                    .await?
                    .ignoring(ignored.clone().unwrap_or_default());

                let stat = match wings
                    .post_servers_server_files_stat(
                        server.uuid,
                        &wings_api::servers_server_files_stat::post::RequestBody {
                            root: "/".into(),
                            files: vec![UPLOAD_ARCHIVE.into()],
                        },
                    )
                    .await
                {
                    Ok(response) => response.entries,
                    Err(wings_api::client::ApiHttpError::Http(StatusCode::NOT_FOUND, _)) => {
                        Vec::new()
                    }
                    Err(err) => return Err(err.into()),
                };

                let Some(entry) = stat.into_iter().find(|entry| {
                    entry.name == UPLOAD_ARCHIVE && entry.file && !entry.directory && entry.size > 0
                }) else {
                    return ApiResponse::error("uploaded modpack archive not found in server root")
                        .with_status(StatusCode::BAD_REQUEST)
                        .ok();
                };
                if entry.size > settings.security.panel_max_archive_bytes {
                    return ApiResponse::error(
                        "uploaded modpack archive exceeds maximum supported size",
                    )
                    .with_status(StatusCode::PAYLOAD_TOO_LARGE)
                    .ok();
                }

                // Stream the uploaded archive from Wings via `/download/file` (Wings's
                // `/files/contents` refuses archive files with HTTP 417) into a bounded tempfile
                // on the panel to inspect its manifest and pre-resolve any CurseForge file IDs
                // without ever passing the CurseForge API key into the install container.
                #[derive(Serialize)]
                struct FileDownloadJwt<'a> {
                    #[serde(flatten)]
                    base: BasePayload,
                    file_path: std::path::PathBuf,
                    ignored_files: &'a [compact_str::CompactString],
                    server_uuid: uuid::Uuid,
                    unique_id: uuid::Uuid,
                    credential: Option<uuid::Uuid>,
                }

                let now = chrono::Utc::now().timestamp();
                let download_jwt = node
                    .create_jwt(
                        &state.database,
                        &state.jwt,
                        &FileDownloadJwt {
                            base: BasePayload {
                                scope: "file-download".into(),
                                issuer: "panel".into(),
                                subject: Some(user.uuid.to_compact_string()),
                                audience: Vec::new(),
                                expiration_time: Some(now + 60),
                                not_before: None,
                                issued_at: Some(now),
                                jwt_id: uuid::Uuid::new_v4().to_compact_string(),
                            },
                            file_path: std::path::PathBuf::from(format!("/{UPLOAD_ARCHIVE}")),
                            ignored_files: ignored.as_deref().unwrap_or(&[]),
                            server_uuid: server.uuid,
                            unique_id: uuid::Uuid::new_v4(),
                            credential: None,
                        },
                    )
                    .await?;

                let encoded_jwt: String =
                    url::form_urlencoded::byte_serialize(download_jwt.as_bytes()).collect();
                let response = wings
                    .request_raw(
                        reqwest::Method::GET,
                        format!("/download/file?token={encoded_jwt}"),
                    )
                    .send()
                    .await
                    .map_err(|err| {
                        crate::providers::user_error(
                            format!("failed to download uploaded archive from node: {err}"),
                            StatusCode::BAD_GATEWAY,
                        )
                    })?;

                if response.status() == reqwest::StatusCode::NOT_FOUND {
                    return ApiResponse::error("uploaded modpack archive not found in server root")
                        .with_status(StatusCode::BAD_REQUEST)
                        .ok();
                }
                if !response.status().is_success() {
                    return ApiResponse::error(format!(
                        "node returned HTTP {} while reading uploaded archive",
                        response.status()
                    ))
                    .with_status(StatusCode::BAD_GATEWAY)
                    .ok();
                }

                let (mut std_file, copied) =
                    read_bounded_stream_to_tempfile(response, &settings.security).await?;

                let security = settings.security.clone();
                let extracted = tokio::task::spawn_blocking(move || {
                    extract_manifest_from_reader(
                        &mut std_file,
                        copied,
                        ManifestLookup::UploadAuto,
                        &security,
                    )
                })
                .await??;

                let curseforge_resolved = match extracted {
                    ExtractedManifest::Modrinth => None,
                    ExtractedManifest::Curseforge(manifest_bytes) => Some(
                        crate::providers::curseforge::resolve_manifest(
                            settings.curseforge_key(),
                            &manifest_bytes,
                            &settings.security,
                        )
                        .await?,
                    ),
                };

                let script = crate::install::script(ScriptOptions {
                    security: &settings.security,
                    source: ScriptSource::Upload {
                        pack_name: &pack_name,
                        version_name: &version_name,
                    },
                    mode: data.mode,
                    accept_eula: data.accept_eula,
                    curseforge_resolved: curseforge_resolved.as_ref(),
                    excluded_mods: &settings.excluded_mods,
                    image: &settings.installer_image,
                })?;
                let display_name = if pack_name.is_empty() {
                    "Uploaded Modpack".to_string()
                } else {
                    pack_name
                };
                let ver_label = if version_name.is_empty() {
                    "upload".to_string()
                } else {
                    version_name.clone()
                };
                (
                    script,
                    "upload".to_string(),
                    ver_label,
                    display_name,
                    version_name,
                )
            }
        };

        // Re-check server status from DB after slow upstream fetches (closes TOCTOU window).
        let fresh = Server::by_uuid(&state.database, server.uuid).await?;
        if is_busy_status(fresh.status) {
            return ApiResponse::error("the server is already installing or restoring a backup")
                .with_status(StatusCode::CONFLICT)
                .ok();
        }
        server.status = fresh.status;
        server.image = fresh.image;

        let docker_image = data
            .docker_image
            .map(|image| image.trim().to_string())
            .filter(|image| *image != server.image);
        if let Some(image) = &docker_image {
            permissions.has_server_permission("startup.docker-image")?;

            if !server
                .egg
                .docker_images
                .values()
                .any(|egg_image| egg_image == image)
            {
                return ApiResponse::error("the specified docker image is not available")
                    .with_status(StatusCode::EXPECTATION_FAILED)
                    .ok();
            }
            if !state
                .settings
                .get()
                .await?
                .server
                .allow_overwriting_custom_docker_image
                && !server
                    .egg
                    .docker_images
                    .values()
                    .any(|egg_image| *egg_image == server.image)
            {
                return ApiResponse::error("overwriting custom docker images is not allowed")
                    .with_status(StatusCode::EXPECTATION_FAILED)
                    .ok();
            }
        }

        // Run to completion even if the client disconnects: the install
        // commits the server status and starts the Wings reinstall together.
        tokio::spawn(async move {
            let previous_image = server.image.clone();
            let cleared_status = if let Some(failed_status) = server.status {
                if !server
                    .try_set_status(state.database.write(), Some(failed_status), None)
                    .await?
                {
                    return ApiResponse::error(
                        "the server is already installing or restoring a backup",
                    )
                    .with_status(StatusCode::CONFLICT)
                    .ok();
                }
                Server::invalidate_cached(&state.database, server.uuid).await;
                Some(failed_status)
            } else {
                None
            };

            if let Some(image) = &docker_image
                && let Err(err) = server
                    .update(
                        &state,
                        UpdateServerOptions {
                            image: Some(image.as_str().into()),
                            ..Default::default()
                        },
                    )
                    .await
            {
                if let Some(prev_status) = cleared_status {
                    let _ = server
                        .try_set_status(state.database.write(), None, Some(prev_status))
                        .await;
                    Server::invalidate_cached(&state.database, server.uuid).await;
                }
                return Err(err.into());
            }

            // Always pass truncate_directory = false; wipe mode is executed inside install.py
            // only AFTER pack.zip, mod files, and loader artifacts finish staging & verification.
            if let Err(err) = server.install(&state, false, Some(script)).await {
                if docker_image.is_some()
                    && let Err(rollback_err) = server
                        .update(
                            &state,
                            UpdateServerOptions {
                                image: Some(previous_image),
                                ..Default::default()
                            },
                        )
                        .await
                {
                    tracing::error!(
                        server = %server.uuid,
                        error = %rollback_err,
                        "failed to roll back docker_image after install error"
                    );
                }
                if let Some(prev_status) = cleared_status {
                    let _ = server
                        .try_set_status(state.database.write(), None, Some(prev_status))
                        .await;
                    Server::invalidate_cached(&state.database, server.uuid).await;
                }
                return Err(err.into());
            }

            activity_logger
                .log(
                    "server:modpacks.install",
                    serde_json::json!({
                        "source": data.provider.as_str(),
                        "provider": data.provider,
                        "project_id": log_project_id,
                        "version_id": log_version_id,
                        "name": log_name,
                        "version": log_version,
                        "mode": data.mode,
                        "accept_eula": data.accept_eula,
                        "docker_image": docker_image,
                    }),
                )
                .await;

            if docker_image.is_some() {
                server.0.batch_sync(&state).await;
            }

            ApiResponse::new_serialized(Response {})
                .with_status(StatusCode::ACCEPTED)
                .ok()
        })
        .await?
    }

    #[cfg(test)]
    mod tests {
        use super::{
            InstallMode, ModpackSource, Payload, Provider, ServerStatus, ValidatedInstallTarget,
            core_permissions, is_busy_status, validate_install_request,
        };
        use garde::Validate;

        #[test]
        fn every_install_mode_needs_core_permissions() {
            assert_eq!(
                core_permissions(ModpackSource::Modrinth, InstallMode::Replace),
                ["settings.install", "files.create", "files.delete"]
            );
            assert_eq!(
                core_permissions(ModpackSource::Modrinth, InstallMode::Wipe),
                ["settings.install"]
            );
            assert_eq!(
                core_permissions(ModpackSource::Upload, InstallMode::Wipe),
                ["settings.install", "files.create"]
            );
            assert_eq!(
                core_permissions(ModpackSource::Upload, InstallMode::Replace),
                ["settings.install", "files.create", "files.delete"]
            );
        }

        #[test]
        fn only_active_transitional_statuses_block_install() {
            assert!(is_busy_status(Some(ServerStatus::Installing)));
            assert!(is_busy_status(Some(ServerStatus::RestoringBackup)));
            assert!(!is_busy_status(Some(ServerStatus::InstallFailed)));
            assert!(!is_busy_status(Some(ServerStatus::BackupRestoreFailed)));
            assert!(!is_busy_status(None));
        }

        #[test]
        fn upload_install_request_deserializes_and_validates() {
            let payload: Payload = serde_json::from_str(
                r#"{"source":"upload","pack_name":"My Pack","version_name":"1.0.0","mode":"replace","accept_eula":true}"#,
            )
            .unwrap();
            assert!(payload.validate().is_ok());
            assert_eq!(
                validate_install_request(&payload).unwrap(),
                ValidatedInstallTarget::Upload {
                    pack_name: "My Pack".into(),
                    version_name: "1.0.0".into(),
                }
            );

            // Missing optional pack_name / version_name is allowed for upload
            let minimal: Payload =
                serde_json::from_str(r#"{"source":"upload","mode":"wipe"}"#).unwrap();
            assert!(minimal.validate().is_ok());
            assert_eq!(
                validate_install_request(&minimal).unwrap(),
                ValidatedInstallTarget::Upload {
                    pack_name: String::new(),
                    version_name: String::new(),
                }
            );

            // Control chars in pack_name rejected
            let bad_ctrl: Payload = serde_json::from_str(
                r#"{"source":"upload","pack_name":"Bad\nName","mode":"replace"}"#,
            )
            .unwrap();
            assert!(validate_install_request(&bad_ctrl).is_err());

            // Blank pack_name rejected
            let blank: Payload =
                serde_json::from_str(r#"{"source":"upload","pack_name":"   ","mode":"replace"}"#)
                    .unwrap();
            assert!(validate_install_request(&blank).is_err());
        }

        #[test]
        fn platform_install_request_requires_project_and_version_ids() {
            let ok: Payload = serde_json::from_str(
                r#"{"provider":"modrinth","project_id":"1KVo5zza","version_id":"abc123","mode":"replace"}"#,
            )
            .unwrap();
            assert!(ok.validate().is_ok());
            assert_eq!(
                validate_install_request(&ok).unwrap(),
                ValidatedInstallTarget::Platform {
                    provider: Provider::Modrinth,
                    project_id: "1KVo5zza".into(),
                    version_id: "abc123".into(),
                }
            );

            let missing_project: Payload = serde_json::from_str(
                r#"{"provider":"curseforge","version_id":"123","mode":"replace"}"#,
            )
            .unwrap();
            assert!(validate_install_request(&missing_project).is_err());

            let missing_version: Payload = serde_json::from_str(
                r#"{"provider":"modrinth","project_id":"1KVo5zza","mode":"replace"}"#,
            )
            .unwrap();
            assert!(validate_install_request(&missing_version).is_err());
        }
    }
}

pub fn router(state: &State) -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .routes(routes!(post::route))
        .with_state(state.clone())
}
