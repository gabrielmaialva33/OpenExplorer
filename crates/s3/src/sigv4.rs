//! AWS Signature Version 4 signing (canonical request, string to sign, HMAC-SHA256 derivation).
//!
//! Uses `sha2::Sha256` and `ring::hmac::HMAC_SHA256` already present in `Cargo.lock`.

use chrono::{DateTime, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use ring::hmac;
use sha2::{Digest, Sha256};

/// SHA-256 hex digest of an empty payload.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Strict AWS RFC 3986 unreserved character set: keep only `A-Z a-z 0-9 - _ . ~`.
pub const AWS_URI_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Encodes a single query key/value or path segment using AWS RFC 3986 rules.
pub fn encode_param(s: &str) -> String {
    utf8_percent_encode(s, AWS_URI_ENCODE).to_string()
}

/// Encodes a canonical URI path segment-by-segment, preserving `/` separators (single-encoded).
pub fn encode_path(path: &str) -> String {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    if trimmed.is_empty() {
        return "/".to_string();
    }
    let mut out = String::with_capacity(trimmed.len() + 8);
    for seg in trimmed.split('/') {
        out.push('/');
        out.push_str(&encode_param(seg));
    }
    out
}

/// Encodes a URL path segment (no leading slash).
pub fn encode_segment(seg: &str) -> String {
    encode_param(seg)
}

/// Lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return EMPTY_SHA256.to_string();
    }
    hex::encode(Sha256::digest(bytes))
}

/// Parameters for one SigV4 signature calculation.
pub struct SignParams<'a> {
    pub method: &'a str,
    /// Raw unencoded path starting with `/` (e.g. `/my-bucket/a b+c.txt`).
    pub path: &'a str,
    /// Unencoded query parameters `(key, value)`. Valueless params use `""` for value.
    pub query: &'a [(&'a str, &'a str)],
    /// `Host` header value (omitting default port 80/443).
    pub host: &'a str,
    /// Additional headers to include in canonical/signed headers (`name`, `value`).
    pub extra_headers: &'a [(&'a str, &'a str)],
    pub payload_hash: &'a str,
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
}

/// Headers produced by [`sign`] / [`sign_at`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedHeaders {
    pub amz_date: String,
    pub content_sha256: String,
    pub authorization: String,
    pub signed_header_names: String,
}

/// Builds the canonical query string sorted by encoded `(key, value)`.
pub fn canonical_query(query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (encode_param(k), encode_param(v)))
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Collapses runs of ASCII whitespace and trims edges per AWS SigV4 header canonicalization.
fn normalize_header_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for ch in value.trim().chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&k, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Signs an S3 request using the current UTC timestamp.
pub fn sign(params: &SignParams<'_>) -> SignedHeaders {
    sign_at(params, Utc::now())
}

/// Signs an S3 request at an explicit UTC timestamp (deterministic for tests).
pub fn sign_at(params: &SignParams<'_>, timestamp: DateTime<Utc>) -> SignedHeaders {
    let amz_date = timestamp.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = &amz_date[..8];
    sign_with_date(params, &amz_date, date_stamp)
}

/// Signs an S3 request using an explicit preformatted `x-amz-date` (`YYYYMMDDTHHMMSSZ`),
/// used by the fake server when verifying incoming requests.
pub fn sign_with_date(params: &SignParams<'_>, amz_date: &str, date_stamp: &str) -> SignedHeaders {
    let canonical_uri = encode_path(params.path);
    let canonical_qs = canonical_query(params.query);

    let mut headers: Vec<(String, String)> = Vec::with_capacity(params.extra_headers.len() + 3);
    headers.push(("host".to_string(), normalize_header_value(params.host)));
    headers.push(("x-amz-content-sha256".to_string(), params.payload_hash.to_string()));
    headers.push(("x-amz-date".to_string(), amz_date.to_string()));
    for &(k, v) in params.extra_headers {
        let lower = k.trim().to_ascii_lowercase();
        if lower == "host" || lower == "x-amz-content-sha256" || lower == "x-amz-date" {
            continue;
        }
        headers.push((lower, normalize_header_value(v)));
    }
    headers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    // Merge duplicate header names with `,` per SigV4 spec.
    let mut merged: Vec<(String, String)> = Vec::with_capacity(headers.len());
    for (k, v) in headers {
        if let Some((last_k, last_v)) = merged.last_mut()
            && *last_k == k
        {
            last_v.push(',');
            last_v.push_str(&v);
            continue;
        }
        merged.push((k, v));
    }

    let mut canonical_headers = String::new();
    let mut signed_names = Vec::with_capacity(merged.len());
    for (k, v) in &merged {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_names.push(k.as_str());
    }
    let signed_header_names = signed_names.join(";");

    let canonical_request = format!(
        "{}\n{canonical_uri}\n{canonical_qs}\n{canonical_headers}\n{signed_header_names}\n{}",
        params.method,
        params.payload_hash,
    );
    let scope = format!("{date_stamp}/{}/s3/aws4_request", params.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes()),
    );

    let k_secret = format!("AWS4{}", params.secret_key);
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, params.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_header_names}, Signature={signature}",
        params.access_key,
    );
    SignedHeaders {
        amz_date: amz_date.to_string(),
        content_sha256: params.payload_hash.to_string(),
        authorization,
        signed_header_names,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Official AWS S3 SigV4 GET Object test vector:
    /// https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html
    #[test]
    fn matches_aws_sigv4_get_object_vector() {
        let ts = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z").unwrap().with_timezone(&Utc);
        let signed = sign_at(
            &SignParams {
                method: "GET",
                path: "/test.txt",
                query: &[],
                host: "examplebucket.s3.amazonaws.com",
                extra_headers: &[("range", "bytes=0-9")],
                payload_hash: EMPTY_SHA256,
                access_key: "AKIAIOSFODNN7EXAMPLE",
                secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                region: "us-east-1",
            },
            ts,
        );
        assert_eq!(signed.amz_date, "20130524T000000Z");
        assert_eq!(signed.signed_header_names, "host;range;x-amz-content-sha256;x-amz-date");
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// Official AWS S3 SigV4 ListObjects test vector (sorted query string).
    #[test]
    fn matches_aws_sigv4_list_objects_vector() {
        let ts = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z").unwrap().with_timezone(&Utc);
        let signed = sign_at(
            &SignParams {
                method: "GET",
                path: "/",
                query: &[("max-keys", "2"), ("prefix", "J")],
                host: "examplebucket.s3.amazonaws.com",
                extra_headers: &[],
                payload_hash: EMPTY_SHA256,
                access_key: "AKIAIOSFODNN7EXAMPLE",
                secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                region: "us-east-1",
            },
            ts,
        );
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
    }

    /// Official AWS S3 SigV4 PUT Object test vector with custom headers.
    #[test]
    fn matches_aws_sigv4_put_object_vector() {
        let ts = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z").unwrap().with_timezone(&Utc);
        let signed = sign_at(
            &SignParams {
                method: "PUT",
                path: "/test$file.text",
                query: &[],
                host: "examplebucket.s3.amazonaws.com",
                extra_headers: &[
                    ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                    ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
                ],
                payload_hash: "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072",
                access_key: "AKIAIOSFODNN7EXAMPLE",
                secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                region: "us-east-1",
            },
            ts,
        );
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class, Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
    }

    #[test]
    fn canonical_uri_and_query_encode_special_chars() {
        assert_eq!(encode_path("/my bucket/a+b/%20/&/açaí.txt"), "/my%20bucket/a%2Bb/%2520/%26/a%C3%A7a%C3%AD.txt");
        assert_eq!(canonical_query(&[("uploads", ""), ("prefix", "a b/"), ("delimiter", "/")]), "delimiter=%2F&prefix=a%20b%2F&uploads=");
        assert_eq!(encode_path("/"), "/");
        assert_eq!(encode_path(""), "/");
    }
}
