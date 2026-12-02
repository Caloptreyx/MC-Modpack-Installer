use super::State;
use utoipa_axum::{router::OpenApiRouter, routes};

mod post {
    use crate::{
        install::{InstallMode, ScriptOptions},
        providers::{Client, Provider},
    };
    use axum::http::StatusCode;
    use garde::Validate;
    use serde::{Deserialize, Serialize};
    use shared::{
        ApiError, GetState,
        models::{
            ByUuid, UpdatableModel,
            server::{GetServer, GetServerActivityLogger, Server, ServerStatus, UpdateServerOptions},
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
    /// previous modpack's files, which core's file routes guard.
    fn core_permissions(mode: InstallMode) -> Vec<&'static str> {
        let mut permissions = vec!["settings.install"];
        if mode == InstallMode::Replace {
            permissions.extend(["files.create", "files.delete"]);
        }
        permissions
    }

    #[derive(ToSchema, Validate, Deserialize)]
    pub struct Payload {
        #[garde(skip)]
        provider: Provider,
        #[garde(length(chars, min = 1, max = 64))]
        #[schema(min_length = 1, max_length = 64)]
        project_id: String,
        #[garde(length(chars, min = 1, max = 64))]
        #[schema(min_length = 1, max_length = 64)]
        version_id: String,
        #[garde(skip)]
        mode: InstallMode,
        /// Writes `eula=true` to eula.txt.
        #[garde(skip)]
        #[serde(default)]
        accept_eula: bool,
        /// Switches the server to this docker image of its egg before installing.
        #[garde(length(chars, min = 2, max = 255))]
        #[schema(min_length = 2, max_length = 255)]
        docker_image: Option<String>,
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
        for permission in core_permissions(data.mode) {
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

        let client = Client::new(&settings, data.provider)?;
        let project = client.project(&state, &data.project_id).await?;
        let pack = client.pack_file(&project, &data.version_id).await?;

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

            if !server.egg.docker_images.values().any(|egg_image| egg_image == image) {
                return ApiResponse::error("the specified docker image is not available")
                    .with_status(StatusCode::EXPECTATION_FAILED)
                    .ok();
            }
            if !state.settings.get().await?.server.allow_overwriting_custom_docker_image
                && !server.egg.docker_images.values().any(|egg_image| *egg_image == server.image)
            {
                return ApiResponse::error("overwriting custom docker images is not allowed")
                    .with_status(StatusCode::EXPECTATION_FAILED)
                    .ok();
            }
        }

        let script = crate::install::script(ScriptOptions {
            provider: data.provider,
            project: &project,
            version_id: &data.version_id,
            pack: &pack,
            mode: data.mode,
            accept_eula: data.accept_eula,
            curseforge_key: client.curseforge_key(),
            excluded_mods: &settings.excluded_mods,
            image: &settings.installer_image,
        });

        // Run to completion even if the client disconnects: the install
        // commits the server status and starts the Wings reinstall together.
        tokio::spawn(async move {
            let previous_image = server.image.clone();
            let cleared_status = if let Some(failed_status) = server.status {
                if !server
                    .try_set_status(state.database.write(), Some(failed_status), None)
                    .await?
                {
                    return ApiResponse::error("the server is already installing or restoring a backup")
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
                        "provider": data.provider,
                        "project_id": project.id,
                        "version_id": data.version_id,
                        "name": project.name,
                        "version": pack.version_name,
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
        use super::{InstallMode, ServerStatus, core_permissions, is_busy_status};

        #[test]
        fn every_install_mode_needs_core_permissions() {
            assert_eq!(
                core_permissions(InstallMode::Replace),
                ["settings.install", "files.create", "files.delete"]
            );
            assert_eq!(core_permissions(InstallMode::Wipe), ["settings.install"]);
        }

        #[test]
        fn only_active_transitional_statuses_block_install() {
            assert!(is_busy_status(Some(ServerStatus::Installing)));
            assert!(is_busy_status(Some(ServerStatus::RestoringBackup)));
            assert!(!is_busy_status(Some(ServerStatus::InstallFailed)));
            assert!(!is_busy_status(Some(ServerStatus::BackupRestoreFailed)));
            assert!(!is_busy_status(None));
        }
    }
}

pub fn router(state: &State) -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .routes(routes!(post::route))
        .with_state(state.clone())
}
