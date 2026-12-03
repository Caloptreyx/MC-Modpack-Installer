use super::State;
use utoipa_axum::{router::OpenApiRouter, routes};

mod filters;
mod install;
mod projects;
mod search;
mod verify;

mod get {
    use crate::{
        detect::{Detection, InstalledModpack},
        install::DockerImage,
    };
    use serde::Serialize;
    use shared::{
        ApiError, GetState,
        models::{
            server::GetServer,
            user::{GetPermissionManager, GetUser},
        },
        response::{ApiResponse, ApiResponseResult},
    };
    use utoipa::ToSchema;

    #[derive(ToSchema, Serialize)]
    struct Providers {
        modrinth: bool,
        curseforge: bool,
    }

    #[derive(ToSchema, Serialize)]
    struct Response {
        #[schema(inline)]
        providers: Providers,
        allow_clean_install: bool,
        #[schema(inline)]
        detected: Detection,
        #[schema(inline)]
        installed: Option<InstalledModpack>,
        #[schema(inline)]
        docker_images: Vec<DockerImage>,
        current_image: String,
        /// Whether the user may switch the docker image while installing.
        can_change_image: bool,
        blocked_projects: Vec<String>,
        recommended_projects: Vec<String>,
    }

    #[utoipa::path(get, path = "/", responses(
        (status = OK, body = inline(Response)),
        (status = UNAUTHORIZED, body = ApiError),
        (status = TOO_MANY_REQUESTS, body = ApiError),
    ), params(
        (
            "server" = uuid::Uuid,
            description = "The server ID",
            example = "123e4567-e89b-12d3-a456-426614174000",
        ),
    ))]
    pub async fn route(
        state: GetState,
        user: GetUser,
        permissions: GetPermissionManager,
        mut server: GetServer,
    ) -> ApiResponseResult {
        permissions.has_server_permission("modpacks.read")?;

        state
            .cache
            .ratelimit("modpacks/overview", 60, 60, user.uuid.to_string())
            .await?;

        let settings = crate::settings::load(&state).await?;
        let (detected, installed) = crate::detect::detect(&state, &mut server).await;

        let image_listed = server.egg.docker_images.values().any(|image| *image == server.image);
        let can_change_image = permissions.has_server_permission("startup.docker-image").is_ok()
            && (image_listed
                || state
                    .settings
                    .get()
                    .await?
                    .server
                    .allow_overwriting_custom_docker_image);

        ApiResponse::new_serialized(Response {
            providers: Providers {
                modrinth: settings.modrinth_enabled,
                curseforge: settings.curseforge_key().is_some(),
            },
            allow_clean_install: settings.allow_clean_install,
            detected,
            installed,
            docker_images: crate::install::docker_images(server.egg.docker_images.iter()),
            current_image: server.image.to_string(),
            can_change_image,
            blocked_projects: settings.blocked_projects,
            recommended_projects: settings.recommended_projects,
        })
        .ok()
    }
}

pub fn router(state: &State) -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .routes(routes!(get::route))
        .nest("/search", search::router(state))
        .nest("/filters", filters::router(state))
        .nest("/projects", projects::router(state))
        .nest("/install", install::router(state))
        .nest("/verify-upload", verify::router(state))
        .with_state(state.clone())
}
