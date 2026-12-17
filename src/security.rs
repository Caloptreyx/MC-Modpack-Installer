use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Administrator-controlled installer policy. Filesystem isolation is not optional.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(default)]
pub struct SecurityPolicy {
    pub require_https: bool,
    pub verify_tls: bool,
    pub block_non_global_ips: bool,
    pub enforce_host_allowlist: bool,
    pub block_url_credentials: bool,
    pub restrict_ports: bool,
    pub strip_sensitive_headers: bool,
    pub require_hashes: bool,
    pub verify_hashes: bool,
    pub verify_sizes: bool,
    pub max_manifest_bytes: u64,
    pub max_mod_metadata_bytes: u64,
    pub max_response_bytes: u64,
    pub max_extract_bytes: u64,
    pub max_extract_files: u64,
    pub max_decompression_ratio: u64,
    pub ratio_check_min_bytes: u64,
    pub installer_timeout_seconds: u64,
    pub request_timeout_seconds: u64,
    pub max_redirects: u64,
    pub max_redirect_repeats: u64,
    pub panel_max_manifest_bytes: u64,
    pub panel_max_archive_bytes: u64,
    pub panel_max_central_directory_bytes: u64,
    pub panel_max_curseforge_files: u64,
    pub panel_max_redirects: u64,
    pub panel_request_timeout_seconds: u64,
    pub panel_connect_timeout_seconds: u64,
    pub panel_read_timeout_seconds: u64,
}

impl Default for SecurityPolicy {
    fn default() -> Self {
        Self {
            require_https: true,
            verify_tls: true,
            block_non_global_ips: true,
            enforce_host_allowlist: true,
            block_url_credentials: true,
            restrict_ports: true,
            strip_sensitive_headers: true,
            require_hashes: true,
            verify_hashes: true,
            verify_sizes: true,
            max_manifest_bytes: 32 * 1024 * 1024,
            max_mod_metadata_bytes: 2 * 1024 * 1024,
            max_response_bytes: 64 * 1024 * 1024,
            max_extract_bytes: 2 * 1024 * 1024 * 1024,
            max_extract_files: 20_000,
            max_decompression_ratio: 100,
            ratio_check_min_bytes: 16 * 1024 * 1024,
            installer_timeout_seconds: 600,
            request_timeout_seconds: 120,
            max_redirects: 10,
            max_redirect_repeats: 4,
            panel_max_manifest_bytes: 16 * 1024 * 1024,
            panel_max_archive_bytes: 512 * 1024 * 1024,
            panel_max_central_directory_bytes: 16 * 1024 * 1024,
            panel_max_curseforge_files: 2_000,
            panel_max_redirects: 5,
            panel_request_timeout_seconds: 180,
            panel_connect_timeout_seconds: 10,
            panel_read_timeout_seconds: 30,
        }
    }
}

impl SecurityPolicy {
    pub fn is_valid(&self) -> bool {
        [
            self.max_manifest_bytes,
            self.max_mod_metadata_bytes,
            self.max_response_bytes,
            self.max_extract_bytes,
            self.max_extract_files,
            self.max_decompression_ratio,
            self.ratio_check_min_bytes,
            self.installer_timeout_seconds,
            self.request_timeout_seconds,
            self.max_redirects,
            self.max_redirect_repeats,
            self.panel_max_manifest_bytes,
            self.panel_max_archive_bytes,
            self.panel_max_central_directory_bytes,
            self.panel_max_curseforge_files,
            self.panel_max_redirects,
            self.panel_request_timeout_seconds,
            self.panel_connect_timeout_seconds,
            self.panel_read_timeout_seconds,
        ]
        .into_iter()
        .all(|value| (1..=1_099_511_627_776).contains(&value))
    }

    pub fn allows_url(&self, raw: &str, hosts: &[&str]) -> bool {
        let Ok(url) = url::Url::parse(raw) else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        matches!(url.scheme(), "https" | "http")
            && (!self.require_https || url.scheme() == "https")
            && (!self.block_url_credentials
                || (url.username().is_empty() && url.password().is_none()))
            && (!self.restrict_ports || url.port().is_none())
            && (!self.enforce_host_allowlist || hosts.iter().any(|allowed| host == *allowed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_preserve_secure_defaults_and_roundtrip() {
        let defaults: SecurityPolicy = serde_json::from_str("{}").unwrap();
        assert!(defaults.require_https && defaults.verify_tls && defaults.block_non_global_ips);
        assert_eq!(defaults.panel_max_archive_bytes, 512 * 1024 * 1024);
        let policy: SecurityPolicy =
            serde_json::from_str(r#"{"block_non_global_ips":false,"max_extract_files":42}"#)
                .unwrap();
        assert!(!policy.block_non_global_ips);
        assert!(policy.require_https);
        let roundtrip: SecurityPolicy =
            serde_json::from_str(&serde_json::to_string(&policy).unwrap()).unwrap();
        assert_eq!(roundtrip.max_extract_files, 42);
        assert!(!roundtrip.block_non_global_ips);
        assert!(roundtrip.is_valid());
    }

    #[test]
    fn limits_are_bounded_and_url_controls_are_independent() {
        let hosts = ["cdn.modrinth.com"];
        let mut policy = SecurityPolicy::default();
        assert!(policy.allows_url("https://cdn.modrinth.com:443/x", &hosts));
        for raw in [
            "http://cdn.modrinth.com/x",
            "https://cdn.modrinth.com:8443/x",
            "https://other.example/x",
            "https://user@cdn.modrinth.com/x",
        ] {
            assert!(!policy.allows_url(raw, &hosts));
        }
        policy.require_https = false;
        assert!(policy.allows_url("http://cdn.modrinth.com/x", &hosts));
        policy.enforce_host_allowlist = false;
        assert!(policy.allows_url("https://other.example/x", &hosts));
        assert!(!policy.allows_url("file:///etc/passwd", &hosts));
        policy.max_extract_files = 0;
        assert!(!policy.is_valid());
        policy.max_extract_files = u64::MAX;
        assert!(!policy.is_valid());
    }
}
