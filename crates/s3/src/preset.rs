//! Provider presets for S3-compatible services: default regions, endpoint templates, URL styles,
//! and safe regional base domains for bucket-region redirects.

use openexplorer_i18n::t;
use serde::{Deserialize, Serialize};

use crate::{Result, store};

/// Built-in S3 provider presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    Aws,
    Wasabi,
    IdriveE2,
    CloudflareR2,
    AlibabaOss,
    FlexibleEngine,
    Custom,
}

impl Preset {
    pub const ALL: [Preset; 7] = [
        Preset::Aws,
        Preset::Wasabi,
        Preset::IdriveE2,
        Preset::CloudflareR2,
        Preset::AlibabaOss,
        Preset::FlexibleEngine,
        Preset::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Aws => "Amazon S3",
            Preset::Wasabi => "Wasabi",
            Preset::IdriveE2 => "iDrive e2",
            Preset::CloudflareR2 => "Cloudflare R2",
            Preset::AlibabaOss => "Alibaba Cloud OSS",
            Preset::FlexibleEngine => "Flexible Engine",
            Preset::Custom => "S3 Compatible",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Preset::Aws => "aws",
            Preset::Wasabi => "wasabi",
            Preset::IdriveE2 => "idrive-e2",
            Preset::CloudflareR2 => "cloudflare-r2",
            Preset::AlibabaOss => "alibaba-oss",
            Preset::FlexibleEngine => "flexible-engine",
            Preset::Custom => "custom",
        }
    }

    pub fn default_region(self) -> &'static str {
        match self {
            Preset::Aws | Preset::Wasabi | Preset::IdriveE2 | Preset::Custom => "us-east-1",
            Preset::CloudflareR2 => "auto",
            Preset::AlibabaOss => "us-west-1",
            Preset::FlexibleEngine => "eu-west-0",
        }
    }

    pub fn default_path_style(self) -> bool {
        matches!(self, Preset::IdriveE2 | Preset::CloudflareR2 | Preset::Custom)
    }

    pub fn endpoint_required(self) -> bool {
        matches!(self, Preset::IdriveE2 | Preset::CloudflareR2 | Preset::Custom)
    }

    pub fn endpoint_placeholder(self) -> &'static str {
        match self {
            Preset::Aws => "https://s3.us-east-1.amazonaws.com",
            Preset::Wasabi => "https://s3.us-east-1.wasabisys.com",
            Preset::IdriveE2 => "https://xxxx.va.idrivee2-21.com",
            Preset::CloudflareR2 => "https://<account-id>.r2.cloudflarestorage.com",
            Preset::AlibabaOss => "https://oss-us-west-1.aliyuncs.com",
            Preset::FlexibleEngine => "https://oss.eu-west-0.prod-cloud-ocb.orange-business.com",
            Preset::Custom => "https://s3.example.com",
        }
    }

    /// Base domain suffix used to guard automatic `301`/`400` bucket-region endpoint rewrites so
    /// signed credentials are never redirected to an unrelated host.
    pub fn base_domain(self) -> Option<&'static str> {
        match self {
            Preset::Aws => Some("amazonaws.com"),
            Preset::Wasabi => Some("wasabisys.com"),
            Preset::AlibabaOss => Some("aliyuncs.com"),
            Preset::FlexibleEngine => Some("prod-cloud-ocb.orange-business.com"),
            Preset::IdriveE2 | Preset::CloudflareR2 | Preset::Custom => None,
        }
    }

    /// Endpoint template for a specific region when the preset has a fixed regional pattern.
    pub fn regional_endpoint(self, region: &str) -> Option<String> {
        let r = region.trim();
        if r.is_empty() || !is_valid_region(r) {
            return None;
        }
        match self {
            Preset::Aws => Some(format!("https://s3.{r}.amazonaws.com")),
            Preset::Wasabi => Some(format!("https://s3.{r}.wasabisys.com")),
            Preset::AlibabaOss => {
                if r.starts_with("oss-") {
                    Some(format!("https://{r}.aliyuncs.com"))
                } else {
                    Some(format!("https://oss-{r}.aliyuncs.com"))
                }
            }
            Preset::FlexibleEngine => Some(format!("https://oss.{r}.prod-cloud-ocb.orange-business.com")),
            Preset::IdriveE2 | Preset::CloudflareR2 | Preset::Custom => None,
        }
    }

    /// Resolves and normalizes an endpoint from optional user input and region.
    pub fn resolve_endpoint(self, raw_endpoint: &str, region: &str) -> Result<String> {
        let trimmed = raw_endpoint.trim();
        let region = if region.trim().is_empty() { self.default_region() } else { region.trim() };
        if !is_valid_region(region) {
            return Err(t!("s3.invalid_region").into());
        }
        if trimmed.is_empty() {
            return self.regional_endpoint(region).ok_or_else(|| t!("s3.enter_the_endpoint").to_string());
        }
        // Cloudflare R2 users often paste just their bare account ID.
        if self == Preset::CloudflareR2
            && !trimmed.is_empty()
            && trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            let expanded = format!("https://{trimmed}.r2.cloudflarestorage.com");
            return store::normalize_endpoint(&expanded);
        }
        let norm = store::normalize_endpoint(trimmed)?;
        if self != Preset::Custom && let Ok(parsed) = url::Url::parse(&norm) && parsed.scheme() == "http" {
            let host = parsed.host_str().unwrap_or("");
            let loopback = matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]");
            if !loopback {
                return Err(t!("s3.invalid_endpoint").into());
            }
        }
        Ok(norm)
    }

    /// Returns whether `host` belongs to this preset's trusted regional base domain.
    pub fn host_matches_domain(self, host: &str) -> bool {
        let Some(base) = self.base_domain() else {
            return false;
        };
        let h = host.trim_end_matches('.').to_ascii_lowercase();
        h == base || h.ends_with(&format!(".{base}"))
    }
}

/// Validates a region string so it cannot inject URL segments or header bytes.
pub fn is_valid_region(region: &str) -> bool {
    !region.is_empty()
        && region.len() <= 64
        && region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_endpoints_resolve_and_validate() {
        assert_eq!(Preset::Aws.resolve_endpoint("", "eu-central-1").unwrap(), "https://s3.eu-central-1.amazonaws.com");
        assert_eq!(Preset::Wasabi.resolve_endpoint("", "eu-west-2").unwrap(), "https://s3.eu-west-2.wasabisys.com");
        assert_eq!(Preset::AlibabaOss.resolve_endpoint("", "cn-hangzhou").unwrap(), "https://oss-cn-hangzhou.aliyuncs.com");
        assert_eq!(Preset::AlibabaOss.resolve_endpoint("", "oss-ap-southeast-1").unwrap(), "https://oss-ap-southeast-1.aliyuncs.com");
        assert_eq!(
            Preset::FlexibleEngine.resolve_endpoint("", "eu-west-0").unwrap(),
            "https://oss.eu-west-0.prod-cloud-ocb.orange-business.com"
        );
        assert_eq!(
            Preset::CloudflareR2.resolve_endpoint("abc123def", "auto").unwrap(),
            "https://abc123def.r2.cloudflarestorage.com"
        );
        assert!(Preset::CloudflareR2.resolve_endpoint("", "auto").is_err());
        assert!(Preset::IdriveE2.resolve_endpoint("", "us-east-1").is_err());
        assert!(Preset::Custom.resolve_endpoint("", "us-east-1").is_err());
        assert!(Preset::Aws.resolve_endpoint("", "us-east-1/evil").is_err());
        assert!(Preset::Aws.resolve_endpoint("http://s3.us-east-1.amazonaws.com", "us-east-1").is_err());
        assert!(Preset::Custom.resolve_endpoint("http://127.0.0.1:9000", "us-east-1").is_ok());
        assert!(Preset::CloudflareR2.resolve_endpoint("acct\\evil", "auto").is_err());
        assert_eq!(Preset::CloudflareR2.resolve_endpoint("acct.evil", "auto").unwrap(), "https://acct.evil");
        assert!(Preset::Aws.resolve_endpoint("http://127.0.0.1:9000", "us-east-1").is_ok());

        assert!(Preset::Aws.host_matches_domain("s3.us-west-2.amazonaws.com"));
        assert!(!Preset::Aws.host_matches_domain("evil-amazonaws.com"));
        assert!(!Preset::Custom.host_matches_domain("s3.example.com"));
    }
}
