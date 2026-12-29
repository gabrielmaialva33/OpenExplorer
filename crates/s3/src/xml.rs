//! Streaming `quick-xml` parsers and escaping builders for S3 REST XML payloads.

use chrono::DateTime;
use openexplorer_i18n::t;
use quick_xml::Reader;
use quick_xml::events::Event;

use crate::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XmlBucket {
    pub name: String,
    pub created: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectEntry {
    pub key: String,
    pub size: u64,
    pub modified: Option<i64>,
    pub etag: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListPage {
    pub is_truncated: bool,
    pub next_continuation_token: Option<String>,
    pub contents: Vec<ObjectEntry>,
    pub common_prefixes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteError {
    pub key: String,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct S3Error {
    pub code: String,
    pub message: String,
    pub region: Option<String>,
    pub endpoint: Option<String>,
}

/// Decodes S3 `encoding-type=url` values (`+` -> space, then percent-decode UTF-8).
/// Apply ONLY to `<Key>` and `<CommonPrefixes><Prefix>`, NEVER to `<NextContinuationToken>`.
pub fn url_decode_s3(raw: &str) -> String {
    let plus_as_space = raw.replace('+', " ");
    percent_encoding::percent_decode_str(&plus_as_space)
        .decode_utf8_lossy()
        .into_owned()
}

/// Parses an RFC 3339 timestamp string into unix epoch milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw.trim()).ok().map(|dt| dt.timestamp_millis())
}

/// Escapes text for XML element bodies.
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn local_name(bytes: &[u8]) -> &[u8] {
    match bytes.iter().rposition(|&b| b == b':') {
        Some(i) => &bytes[i + 1..],
        None => bytes,
    }
}

fn parse_text_events(xml: &str, mut on_text: impl FnMut(&[&str], &str)) -> Result<()> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<String> = Vec::new();
    let mut buf = Vec::new();
    let mut cur_text = String::new();
    let mut has_text = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                // Container elements in S3 XML have no mixed text; discard indentation before child tags.
                cur_text.clear();
                has_text = false;
                let name = String::from_utf8_lossy(local_name(e.name().as_ref())).into_owned();
                stack.push(name);
            }
            Ok(Event::Empty(e)) => {
                // Self-closing elements such as `<DeleteResult/>` still establish their root/tag.
                cur_text.clear();
                has_text = false;
                let name = String::from_utf8_lossy(local_name(e.name().as_ref())).into_owned();
                stack.push(name);
                let refs: Vec<&str> = stack.iter().map(String::as_str).collect();
                on_text(&refs, "");
                stack.pop();
            }
            Ok(Event::End(_)) => {
                if !stack.is_empty() {
                    let refs: Vec<&str> = stack.iter().map(String::as_str).collect();
                    if has_text {
                        on_text(&refs, &cur_text);
                    } else {
                        on_text(&refs, "");
                    }
                    cur_text.clear();
                    has_text = false;
                    stack.pop();
                }
            }
            Ok(Event::Text(e)) => {
                if let Ok(t) = e.decode() {
                    cur_text.push_str(&t);
                    has_text = true;
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if let Ok(raw) = e.decode() {
                    match raw.as_ref() {
                        "amp" => cur_text.push('&'),
                        "lt" => cur_text.push('<'),
                        "gt" => cur_text.push('>'),
                        "quot" => cur_text.push('"'),
                        "apos" => cur_text.push('\''),
                        other if other.starts_with('#') => {
                            let code = if let Some(hex) = other.strip_prefix("#x").or_else(|| other.strip_prefix("#X")) {
                                u32::from_str_radix(hex, 16).ok()
                            } else {
                                other[1..].parse::<u32>().ok()
                            };
                            if let Some(ch) = code.and_then(char::from_u32) {
                                cur_text.push(ch);
                            }
                        }
                        _ => {}
                    }
                    has_text = true;
                }
            }
            Ok(Event::CData(e)) => {
                if let Ok(t) = e.decode() {
                    cur_text.push_str(&t);
                    has_text = true;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => return Err(t!("s3.unexpected_answer").into()),
            _ => {}
        }
        buf.clear();
    }
    if !stack.is_empty() {
        return Err(t!("s3.unexpected_answer").into());
    }
    Ok(())
}

/// Parses an S3 XML `<Error>` response body, if present.
pub fn parse_error(xml: &str) -> Option<S3Error> {
    let mut is_error = false;
    let mut err = S3Error::default();
    let ok = parse_text_events(xml, |path, val| {
        if path.first() == Some(&"Error") {
            is_error = true;
        }
        match path {
            ["Error", "Code"] => err.code = val.trim().to_string(),
            ["Error", "Message"] => err.message = val.trim().to_string(),
            ["Error", "Region"] if !val.trim().is_empty() => err.region = Some(val.trim().to_string()),
            ["Error", "Endpoint"] if !val.trim().is_empty() => err.endpoint = Some(val.trim().to_string()),
            _ => {}
        }
    });
    (ok.is_ok() && is_error && (!err.code.is_empty() || !err.message.is_empty())).then_some(err)
}

/// Parses `ListAllMyBucketsResult`.
pub fn parse_list_buckets(xml: &str) -> Result<Vec<XmlBucket>> {
    let mut saw_root = false;
    let mut out = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_created: Option<i64> = None;
    parse_text_events(xml, |path, val| {
        if path.first() == Some(&"ListAllMyBucketsResult") {
            saw_root = true;
        }
        match path {
            ["ListAllMyBucketsResult", "Buckets", "Bucket", "Name"] => {
                cur_name = Some(val.trim().to_string());
            }
            ["ListAllMyBucketsResult", "Buckets", "Bucket", "CreationDate"] => {
                cur_created = parse_rfc3339_ms(val);
            }
            ["ListAllMyBucketsResult", "Buckets", "Bucket"] => {
                if let Some(name) = cur_name.take()
                    && crate::api::is_valid_bucket(&name)
                {
                    out.push(XmlBucket { name, created: cur_created.take() });
                } else {
                    cur_created = None;
                }
            }
            _ => {}
        }
    })?;
    if !saw_root {
        return Err(t!("s3.unexpected_answer").into());
    }
    Ok(out)
}

/// Parses `ListBucketResult` (`ListObjectsV2`).
pub fn parse_list_objects_v2(xml: &str) -> Result<ListPage> {
    let mut saw_root = false;
    let mut page = ListPage::default();
    let mut url_encoded = false;
    let mut cur_key: Option<String> = None;
    let mut cur_size: u64 = 0;
    let mut cur_mod: Option<i64> = None;
    let mut cur_etag: Option<String> = None;

    parse_text_events(xml, |path, val| {
        if path.first() == Some(&"ListBucketResult") {
            saw_root = true;
        }
        match path {
            ["ListBucketResult", "EncodingType"] => {
                url_encoded = val.trim().eq_ignore_ascii_case("url");
            }
            ["ListBucketResult", "IsTruncated"] => {
                page.is_truncated = val.trim().eq_ignore_ascii_case("true");
            }
            ["ListBucketResult", "NextContinuationToken"] if !val.is_empty() => {
                // Continuation tokens are opaque and must NEVER be URL-decoded.
                page.next_continuation_token = Some(val.to_string());
            }
            ["ListBucketResult", "Contents", "Key"] => {
                cur_key = Some(val.to_string());
            }
            ["ListBucketResult", "Contents", "Size"] => {
                cur_size = val.trim().parse().unwrap_or(0);
            }
            ["ListBucketResult", "Contents", "LastModified"] => {
                cur_mod = parse_rfc3339_ms(val);
            }
            ["ListBucketResult", "Contents", "ETag"] if !val.trim().is_empty() => {
                cur_etag = Some(val.trim().to_string());
            }
            ["ListBucketResult", "Contents"] => {
                if let Some(key) = cur_key.take() {
                    page.contents.push(ObjectEntry { key, size: cur_size, modified: cur_mod.take(), etag: cur_etag.take() });
                } else {
                    cur_mod = None;
                    cur_etag = None;
                }
                cur_size = 0;
            }
            ["ListBucketResult", "CommonPrefixes", "Prefix"] if !val.is_empty() => {
                page.common_prefixes.push(val.to_string());
            }
            _ => {}
        }
    })?;
    if !saw_root {
        return Err(t!("s3.unexpected_answer").into());
    }
    if page.is_truncated && page.next_continuation_token.is_none() {
        return Err(t!("s3.unexpected_answer").into());
    }

    // Decode Key and CommonPrefixes only when `<EncodingType>url</EncodingType>` was specified
    // (safe even if `<EncodingType>` appeared after `<Contents>` in an unusual response).
    if url_encoded {
        for obj in &mut page.contents {
            obj.key = url_decode_s3(&obj.key);
        }
        for p in &mut page.common_prefixes {
            *p = url_decode_s3(p);
        }
    }
    Ok(page)
}

/// Parses `InitiateMultipartUploadResult` -> `UploadId`.
pub fn parse_initiate_multipart(xml: &str) -> Result<String> {
    let mut upload_id = None;
    parse_text_events(xml, |path, val| {
        if matches!(path, ["InitiateMultipartUploadResult", "UploadId"]) && !val.trim().is_empty() {
            upload_id = Some(val.trim().to_string());
        }
    })?;
    upload_id.ok_or_else(|| t!("s3.unexpected_answer").into())
}

/// Parses `CopyObjectResult` or `CopyPartResult`, rejecting HTTP 200 XML `<Error>` bodies.
pub fn parse_copy_etag(xml: &str) -> std::result::Result<String, CopyXmlError> {
    if let Some(err) = parse_error(xml) {
        return Err(CopyXmlError::S3(err));
    }
    let mut etag = None;
    let res = parse_text_events(xml, |path, val| {
        if matches!(path, ["CopyObjectResult", "ETag"] | ["CopyPartResult", "ETag"]) && !val.trim().is_empty() {
            etag = Some(val.trim().to_string());
        }
    });
    if res.is_err() {
        return Err(CopyXmlError::Parse);
    }
    etag.ok_or(CopyXmlError::Parse)
}

/// Parses `CompleteMultipartUploadResult`, rejecting HTTP 200 XML `<Error>` bodies.
pub fn parse_complete_multipart(xml: &str) -> std::result::Result<String, CopyXmlError> {
    if let Some(err) = parse_error(xml) {
        return Err(CopyXmlError::S3(err));
    }
    let mut etag = None;
    let res = parse_text_events(xml, |path, val| {
        if matches!(path, ["CompleteMultipartUploadResult", "ETag"]) && !val.trim().is_empty() {
            etag = Some(val.trim().to_string());
        }
    });
    if res.is_err() {
        return Err(CopyXmlError::Parse);
    }
    etag.ok_or(CopyXmlError::Parse)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyXmlError {
    S3(S3Error),
    Parse,
}

/// Parses `DeleteResult` returning any per-object errors.
pub fn parse_delete_objects(xml: &str) -> Result<Vec<DeleteError>> {
    let mut saw_root = false;
    let mut errors = Vec::new();
    let mut cur_key = String::new();
    let mut cur_code = String::new();
    let mut cur_msg = String::new();
    parse_text_events(xml, |path, val| {
        if path.first() == Some(&"DeleteResult") {
            saw_root = true;
        }
        match path {
            ["DeleteResult", "Error", "Key"] => cur_key = val.to_string(),
            ["DeleteResult", "Error", "Code"] => cur_code = val.trim().to_string(),
            ["DeleteResult", "Error", "Message"] => cur_msg = val.trim().to_string(),
            ["DeleteResult", "Error"] if !cur_key.is_empty() || !cur_code.is_empty() => {
                errors.push(DeleteError {
                    key: std::mem::take(&mut cur_key),
                    code: std::mem::take(&mut cur_code),
                    message: std::mem::take(&mut cur_msg),
                });
            }
            _ => {}
        }
    })?;
    if !saw_root {
        return Err(t!("s3.unexpected_answer").into());
    }
    Ok(errors)
}

/// Builds a `<CompleteMultipartUpload>` XML body from `(part_number, etag)` pairs.
pub fn build_complete_multipart(parts: &[(u32, &str)]) -> Vec<u8> {
    let mut out = String::with_capacity(parts.len() * 64 + 64);
    out.push_str("<CompleteMultipartUpload>");
    for (num, etag) in parts {
        out.push_str("<Part><PartNumber>");
        out.push_str(&num.to_string());
        out.push_str("</PartNumber><ETag>");
        out.push_str(&escape_xml(etag));
        out.push_str("</ETag></Part>");
    }
    out.push_str("</CompleteMultipartUpload>");
    out.into_bytes()
}

/// Builds a `<Delete>` XML body for multi-object `POST ?delete`.
pub fn build_delete_objects(keys: &[&str]) -> Vec<u8> {
    let mut out = String::with_capacity(keys.len() * 48 + 48);
    out.push_str("<Delete><Quiet>true</Quiet>");
    for k in keys {
        out.push_str("<Object><Key>");
        out.push_str(&escape_xml(k));
        out.push_str("</Key></Object>");
    }
    out.push_str("</Delete>");
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_objects_v2_url_decodes_keys_and_prefixes_only_not_token() {
        let xml = r#"<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
            <EncodingType>url</EncodingType>
            <IsTruncated>true</IsTruncated>
            <NextContinuationToken>tok+with/chars%20==</NextContinuationToken>
            <Contents>
                <Key>dir/hello+world%2Bplus%2520%26%20a%C3%A7a%C3%AD.txt</Key>
                <LastModified>2025-01-02T03:04:05.000Z</LastModified>
                <ETag>&quot;d41d8cd98f00b204e9800998ecf8427e&quot;</ETag>
                <Size>42</Size>
            </Contents>
            <CommonPrefixes><Prefix>dir/sub+folder%261/</Prefix></CommonPrefixes>
        </ListBucketResult>"#;
        let page = parse_list_objects_v2(xml).unwrap();
        assert!(page.is_truncated);
        assert_eq!(page.next_continuation_token.as_deref(), Some("tok+with/chars%20=="));
        assert_eq!(page.contents.len(), 1);
        assert_eq!(page.contents[0].key, "dir/hello world+plus%20& açaí.txt");
        assert_eq!(page.contents[0].size, 42);
        assert_eq!(page.contents[0].etag.as_deref(), Some("\"d41d8cd98f00b204e9800998ecf8427e\""));
        assert_eq!(page.common_prefixes, ["dir/sub folder&1/"]);
    }

    #[test]
    fn copy_and_complete_detect_http_200_xml_error() {
        let err_xml = "<Error><Code>SlowDown</Code><Message>Reduce request rate</Message></Error>";
        assert_eq!(
            parse_copy_etag(err_xml),
            Err(CopyXmlError::S3(S3Error { code: "SlowDown".into(), message: "Reduce request rate".into(), region: None, endpoint: None }))
        );
        assert_eq!(
            parse_complete_multipart(err_xml),
            Err(CopyXmlError::S3(S3Error { code: "SlowDown".into(), message: "Reduce request rate".into(), region: None, endpoint: None }))
        );
        assert_eq!(parse_copy_etag("<CopyObjectResult><ETag>\"abc\"</ETag></CopyObjectResult>"), Ok("\"abc\"".into()));
    }

    #[test]
    fn builders_escape_xml_special_characters() {
        let del = String::from_utf8(build_delete_objects(&["a&b<c>.txt"])).unwrap();
        assert!(del.contains("<Key>a&amp;b&lt;c&gt;.txt</Key>"), "{del}");
        let comp = String::from_utf8(build_complete_multipart(&[(1, "\"etag1\"")])).unwrap();
        assert!(comp.contains("<PartNumber>1</PartNumber><ETag>&quot;etag1&quot;</ETag>"), "{comp}");
    }

    #[test]
    fn list_buckets_skips_invalid_bucket_names() {
        let xml = r#"<ListAllMyBucketsResult><Buckets>
            <Bucket><Name>my-bucket.1</Name></Bucket>
            <Bucket><Name>..</Name></Bucket>
            <Bucket><Name>bad/bucket</Name></Bucket>
            <Bucket><Name>a@b</Name></Bucket>
        </Buckets></ListAllMyBucketsResult>"#;
        let buckets = parse_list_buckets(xml).unwrap();
        let names: Vec<&str> = buckets.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["my-bucket.1"]);
    }

    #[test]
    fn parsers_reject_truncated_html_and_200_error_bodies() {
        let err_xml = "<Error><Code>InternalError</Code><Message>Boom</Message></Error>";
        let closed_then_cut = "<ListBucketResult><Contents><Key>a</Key></Contents><Contents><Key>b";
        for bad in ["", "<html>captive portal</html>", err_xml, closed_then_cut] {
            assert!(parse_list_buckets(bad).is_err(), "buckets accepted {bad:?}");
            assert!(parse_list_objects_v2(bad).is_err(), "list accepted {bad:?}");
            assert!(parse_delete_objects(bad).is_err(), "delete accepted {bad:?}");
        }
        assert_eq!(parse_delete_objects("<DeleteResult/>").unwrap().len(), 0);
        assert_eq!(
            parse_delete_objects(r#"<DeleteResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"/>"#).unwrap().len(),
            0
        );
        assert!(parse_list_objects_v2("<ListBucketResult/>").unwrap().contents.is_empty());
        assert!(parse_list_buckets("<ListAllMyBucketsResult/>").unwrap().is_empty());
    }

    #[test]
    fn list_objects_v2_rejects_truncated_page_without_continuation_token() {
        let missing = "<ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>a</Key></Contents></ListBucketResult>";
        let empty = "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken></NextContinuationToken><Contents><Key>a</Key></Contents></ListBucketResult>";
        let valid = "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>tok2</NextContinuationToken><Contents><Key>a</Key></Contents></ListBucketResult>";
        assert!(parse_list_objects_v2(missing).is_err());
        assert!(parse_list_objects_v2(empty).is_err());
        let page = parse_list_objects_v2(valid).unwrap();
        assert!(page.is_truncated);
        assert_eq!(page.next_continuation_token.as_deref(), Some("tok2"));
    }
}
