//! Shared Key request signing and SAS (service and user delegation) signing.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{KeyInit, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::Sha256;

/// The Blob service version every request sends and every SAS signs.
pub const VERSION: &str = "2022-11-02";

/// Characters left as-is in a blob path segment.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
/// Characters left as-is in a query value.
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(crate) fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|s| utf8_percent_encode(s, SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn encode_query(value: &str) -> String {
    utf8_percent_encode(value, QUERY).to_string()
}

pub(crate) fn hmac_base64(key: &[u8], message: &str) -> String {
    let mut mac = hmac::Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(message.as_bytes());
    STANDARD.encode(mac.finalize().into_bytes())
}

pub(crate) fn decode_key(key: &str) -> laravel::Result<Vec<u8>> {
    STANDARD
        .decode(key.trim())
        .map_err(|_| crate::config::config_error("the account key isn't valid base64"))
}

/// The Shared Key string to sign for a request.
///
/// `headers` are all the request's headers, lowercase names. `url` is the full request URL.
pub(crate) fn shared_key_string(
    method: &str,
    url: &url::Url,
    account: &str,
    headers: &[(String, String)],
) -> String {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| v.as_str())
    };
    let length = match get("content-length") {
        "0" => "",
        other => other,
    };
    let mut ms: Vec<(&str, &str)> = headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-ms-"))
        .map(|(k, v)| (k.as_str(), v.trim()))
        .collect();
    ms.sort_by(|a, b| a.0.cmp(b.0));
    let mut canonical_headers = String::new();
    for (k, v) in ms {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
    }
    let mut resource = format!("/{account}{}", url.path());
    let mut query: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.into_owned()))
        .collect();
    query.sort();
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    for (k, v) in query {
        match grouped.last_mut() {
            Some((last, values)) if *last == k => values.push(v),
            _ => grouped.push((k, vec![v])),
        }
    }
    for (k, values) in grouped {
        resource.push('\n');
        resource.push_str(&k);
        resource.push(':');
        resource.push_str(&values.join(","));
    }
    [
        method,
        get("content-encoding"),
        get("content-language"),
        length,
        get("content-md5"),
        get("content-type"),
        "", // Date: x-ms-date is sent instead
        get("if-modified-since"),
        get("if-match"),
        get("if-none-match"),
        get("if-unmodified-since"),
        get("range"),
    ]
    .join("\n")
        + "\n"
        + &canonical_headers
        + &resource
}

/// What a SAS signs: permissions, times and response header overrides.
#[derive(Clone, Debug, Default)]
pub(crate) struct SasParams {
    pub permissions: String,
    pub start: Option<String>,
    pub expiry: String,
    pub protocol: Option<String>,
    pub cache_control: Option<String>,
    pub content_disposition: Option<String>,
    pub content_encoding: Option<String>,
    pub content_language: Option<String>,
    pub content_type: Option<String>,
}

impl SasParams {
    fn overrides(&self) -> [&str; 5] {
        [
            self.cache_control.as_deref().unwrap_or(""),
            self.content_disposition.as_deref().unwrap_or(""),
            self.content_encoding.as_deref().unwrap_or(""),
            self.content_language.as_deref().unwrap_or(""),
            self.content_type.as_deref().unwrap_or(""),
        ]
    }

    fn query(&self, signature: &str, extra: &[(&str, &str)]) -> String {
        let mut q: Vec<(&str, &str)> = vec![("sv", VERSION)];
        if let Some(st) = &self.start {
            q.push(("st", st));
        }
        q.push(("se", &self.expiry));
        q.push(("sr", "b"));
        q.push(("sp", &self.permissions));
        if let Some(spr) = &self.protocol {
            q.push(("spr", spr));
        }
        q.extend_from_slice(extra);
        let names = ["rscc", "rscd", "rsce", "rscl", "rsct"];
        for (name, value) in names.iter().zip(self.overrides()) {
            if !value.is_empty() {
                q.push((name, value));
            }
        }
        q.push(("sig", signature));
        q.iter()
            .map(|(k, v)| format!("{k}={}", encode_query(v)))
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// A service SAS for one blob, signed with the account key.
pub(crate) fn service_sas(
    key: &[u8],
    account: &str,
    container: &str,
    blob: &str,
    p: &SasParams,
) -> String {
    let resource = format!("/blob/{account}/{container}/{blob}");
    let o = p.overrides();
    let to_sign = [
        p.permissions.as_str(),
        p.start.as_deref().unwrap_or(""),
        &p.expiry,
        &resource,
        "", // signed identifier
        "", // signed IP
        p.protocol.as_deref().unwrap_or(""),
        VERSION,
        "b",
        "", // snapshot time
        "", // encryption scope
        o[0],
        o[1],
        o[2],
        o[3],
        o[4],
    ]
    .join("\n");
    p.query(&hmac_base64(key, &to_sign), &[])
}

/// A user delegation key from Get User Delegation Key.
#[derive(Clone, Debug, Default)]
pub(crate) struct DelegationKey {
    pub oid: String,
    pub tid: String,
    pub start: String,
    pub expiry: String,
    pub service: String,
    pub version: String,
    pub value: String,
}

/// A user delegation SAS for one blob.
pub(crate) fn user_delegation_sas(
    key: &DelegationKey,
    account: &str,
    container: &str,
    blob: &str,
    p: &SasParams,
) -> laravel::Result<String> {
    let resource = format!("/blob/{account}/{container}/{blob}");
    let o = p.overrides();
    let to_sign = [
        p.permissions.as_str(),
        p.start.as_deref().unwrap_or(""),
        &p.expiry,
        &resource,
        &key.oid,
        &key.tid,
        &key.start,
        &key.expiry,
        &key.service,
        &key.version,
        "", // authorized user object id
        "", // unauthorized user object id
        "", // correlation id
        "", // signed IP
        p.protocol.as_deref().unwrap_or(""),
        VERSION,
        "b",
        "", // snapshot time
        "", // encryption scope
        o[0],
        o[1],
        o[2],
        o[3],
        o[4],
    ]
    .join("\n");
    let signature = hmac_base64(&decode_key(&key.value)?, &to_sign);
    Ok(p.query(
        &signature,
        &[
            ("skoid", &key.oid),
            ("sktid", &key.tid),
            ("skt", &key.start),
            ("ske", &key.expiry),
            ("sks", &key.service),
            ("skv", &key.version),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_key_string_matches_the_documented_layout() {
        let url = url::Url::parse(
            "http://127.0.0.1:10000/devstoreaccount1/box/a%20b.txt?comp=metadata&timeout=30",
        )
        .unwrap();
        let headers = vec![
            ("content-length".to_owned(), "0".to_owned()),
            ("x-ms-version".to_owned(), VERSION.to_owned()),
            (
                "x-ms-date".to_owned(),
                "Tue, 24 Dec 2026 10:00:00 GMT".to_owned(),
            ),
        ];
        let s = shared_key_string("PUT", &url, "devstoreaccount1", &headers);
        assert_eq!(
            s,
            "PUT\n\n\n\n\n\n\n\n\n\n\n\nx-ms-date:Tue, 24 Dec 2026 10:00:00 GMT\nx-ms-version:2022-11-02\n\
             /devstoreaccount1/devstoreaccount1/box/a%20b.txt\ncomp:metadata\ntimeout:30"
        );
    }

    #[test]
    fn sas_query_has_signature_and_overrides() {
        let p = SasParams {
            permissions: "r".into(),
            expiry: "2026-12-24T10:00:00Z".into(),
            content_disposition: Some("attachment; filename=\"a.pdf\"".into()),
            ..SasParams::default()
        };
        let q = service_sas(b"key", "acme", "box", "a.pdf", &p);
        assert!(
            q.starts_with("sv=2022-11-02&se=2026-12-24T10%3A00%3A00Z&sr=b&sp=r&rscd=attachment")
        );
        assert!(q.contains("&sig="));
    }

    #[test]
    fn paths_are_encoded_per_segment() {
        assert_eq!(encode_path("a b/ü?.txt"), "a%20b/%C3%BC%3F.txt");
    }
}
