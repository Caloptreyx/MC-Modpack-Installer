use super::State;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

/// Settings as shown to administrators; the CurseForge API key is write-only.
#[derive(ToSchema, Serialize)]
pub struct AdminSettings {
    security: crate::security::SecurityPolicy,
    modrinth_enabled: bool,
    curseforge_enabled: bool,
    curseforge_configured: bool,
    allow_clean_install: bool,
    installer_image: String,
    excluded_mods: Vec<String>,
    blocked_projects: Vec<String>,
    recommended_projects: Vec<String>,
}

impl From<&crate::settings::ExtensionSettingsData> for AdminSettings {
    fn from(settings: &crate::settings::ExtensionSettingsData) -> Self {
        Self {
            security: settings.security.clone(),
            modrinth_enabled: settings.modrinth_enabled,
            curseforge_enabled: settings.curseforge_enabled,
            curseforge_configured: settings
                .curseforge_api_key
                .as_deref()
                .is_some_and(|key| !key.is_empty()),
            allow_clean_install: settings.allow_clean_install,
            installer_image: settings.installer_image.clone(),
            excluded_mods: settings.excluded_mods.clone(),
            blocked_projects: settings.blocked_projects.clone(),
            recommended_projects: settings.recommended_projects.clone(),
        }
    }
}

mod get {
    use super::AdminSettings;
    use serde::Serialize;
    use shared::{
        ApiError, GetState,
        models::user::GetPermissionManager,
        response::{ApiResponse, ApiResponseResult},
    };
    use utoipa::ToSchema;

    #[derive(ToSchema, Serialize)]
    struct Response {
        #[schema(inline)]
        settings: AdminSettings,
    }

    #[utoipa::path(get, path = "/", responses(
        (status = OK, body = inline(Response)),
        (status = UNAUTHORIZED, body = ApiError),
    ))]
    pub async fn route(state: GetState, permissions: GetPermissionManager) -> ApiResponseResult {
        permissions.has_admin_permission("modpacks.read")?;

        let settings = crate::settings::load(&state).await?;

        ApiResponse::new_serialized(Response {
            settings: AdminSettings::from(&settings),
        })
        .ok()
    }
}

mod put {
    use super::AdminSettings;
    use crate::settings::ExtensionSettingsData;
    use axum::http::StatusCode;
    use garde::Validate;
    use serde::{Deserialize, Serialize};
    use shared::{
        ApiError, GetState,
        models::{
            admin_activity::GetAdminActivityLogger,
            user::{GetPermissionManager, GetUser},
        },
        response::{ApiResponse, ApiResponseResult},
    };
    use utoipa::ToSchema;

    #[derive(ToSchema, Validate, Deserialize)]
    pub struct Payload {
        #[serde(default)]
        #[garde(skip)]
        security: Option<crate::security::SecurityPolicy>,
        #[garde(skip)]
        modrinth_enabled: bool,
        #[garde(skip)]
        curseforge_enabled: bool,
        /// Omit to keep the stored key, send an empty string to remove it.
        #[garde(length(chars, max = 255))]
        #[schema(max_length = 255)]
        curseforge_api_key: Option<String>,
        #[garde(skip)]
        allow_clean_install: bool,
        #[garde(length(chars, min = 1, max = 255))]
        #[schema(min_length = 1, max_length = 255)]
        installer_image: String,
        #[garde(length(max = 200), inner(length(chars, min = 1, max = 128)))]
        excluded_mods: Vec<String>,
        #[serde(default)]
        #[garde(length(max = 200), inner(length(chars, min = 1, max = 128)))]
        blocked_projects: Vec<String>,
        #[serde(default)]
        #[garde(length(max = 200), inner(length(chars, min = 1, max = 128)))]
        recommended_projects: Vec<String>,
    }

    #[derive(ToSchema, Serialize)]
    struct Response {
        #[schema(inline)]
        settings: AdminSettings,
    }

    #[utoipa::path(put, path = "/", responses(
        (status = OK, body = inline(Response)),
        (status = BAD_REQUEST, body = ApiError),
        (status = UNAUTHORIZED, body = ApiError),
        (status = TOO_MANY_REQUESTS, body = ApiError),
    ), request_body = inline(Payload))]
    pub async fn route(
        state: GetState,
        user: GetUser,
        permissions: GetPermissionManager,
        activity_logger: GetAdminActivityLogger,
        shared::Payload(data): shared::Payload<Payload>,
    ) -> ApiResponseResult {
        permissions.has_admin_permission("modpacks.manage")?;

        state
            .cache
            .ratelimit("modpacks/admin/settings", 20, 60, user.uuid.to_string())
            .await?;

        if let Err(errors) = shared::utils::validate_data(&data) {
            return ApiResponse::new_serialized(ApiError::new_strings_value(errors))
                .with_status(StatusCode::BAD_REQUEST)
                .ok();
        }

        let installer_image = data.installer_image.trim().to_string();
        if data
            .security
            .as_ref()
            .is_some_and(|policy| !policy.is_valid())
        {
            return ApiResponse::error(
                "security limits must be integers between 1 and 1099511627776",
            )
            .with_status(StatusCode::BAD_REQUEST)
            .ok();
        }
        if installer_image.is_empty() || installer_image.chars().any(char::is_whitespace) {
            return ApiResponse::error(
                "the installer image must be non-empty and must not contain whitespace",
            )
            .with_status(StatusCode::BAD_REQUEST)
            .ok();
        }

        let new_api_key = match data.curseforge_api_key {
            Some(key) => {
                // a pasted key with a trailing newline is not a valid header value
                let trimmed = key.trim();
                if trimmed.is_empty() {
                    Some(None)
                } else {
                    crate::providers::curseforge::api_key_header(trimmed)?;
                    Some(Some(trimmed.to_string()))
                }
            }
            None => None,
        };

        let blocked_projects = match crate::settings::normalize_project_refs(
            data.blocked_projects.iter().map(String::as_str),
        ) {
            Ok(list) => list,
            Err(invalid) => {
                return ApiResponse::error(format!(
                    "invalid blocked modpack entry '{invalid}': expected modrinth:<id-or-slug> or curseforge:<id>"
                ))
                .with_status(StatusCode::BAD_REQUEST)
                .ok();
            }
        };
        let recommended_projects = match crate::settings::normalize_project_refs(
            data.recommended_projects.iter().map(String::as_str),
        ) {
            Ok(list) => list,
            Err(invalid) => {
                return ApiResponse::error(format!(
                    "invalid recommended modpack entry '{invalid}': expected modrinth:<id-or-slug> or curseforge:<id>"
                ))
                .with_status(StatusCode::BAD_REQUEST)
                .ok();
            }
        };

        let key_changed = new_api_key.is_some();
        let mut settings = state.settings.get_mut().await?;
        let extension = settings.find_mut_extension_settings::<ExtensionSettingsData>()?;
        extension.modrinth_enabled = data.modrinth_enabled;
        if let Some(security) = data.security {
            extension.security = security;
        }
        extension.curseforge_enabled = data.curseforge_enabled;
        if let Some(key) = new_api_key {
            extension.curseforge_api_key = key;
        }
        extension.allow_clean_install = data.allow_clean_install;
        extension.installer_image = installer_image;
        extension.excluded_mods = data
            .excluded_mods
            .iter()
            .map(|entry| entry.trim().to_string())
            .filter(|entry| !entry.is_empty())
            .collect();
        extension.blocked_projects = blocked_projects;
        extension.recommended_projects = recommended_projects;
        let response = AdminSettings::from(&*extension);
        settings.save().await?;

        activity_logger
            .log(
                "modpacks:settings.update",
                serde_json::json!({
                    "modrinth_enabled": response.modrinth_enabled,
                    "security": response.security,
                    "curseforge_enabled": response.curseforge_enabled,
                    "curseforge_api_key_changed": key_changed,
                    "allow_clean_install": response.allow_clean_install,
                    "installer_image": response.installer_image,
                    "excluded_mods": response.excluded_mods,
                    "blocked_projects": response.blocked_projects,
                    "recommended_projects": response.recommended_projects,
                }),
            )
            .await;

        ApiResponse::new_serialized(Response { settings: response }).ok()
    }
}

pub fn router(state: &State) -> OpenApiRouter<State> {
    OpenApiRouter::new()
        .routes(routes!(get::route))
        .routes(routes!(put::route))
        .with_state(state.clone())
}
