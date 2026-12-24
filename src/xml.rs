//! The few XML shapes the Blob service returns, read without a full parser.

/// The inner text of each `<tag>` element, entity-decoded, in order.
#[cfg(test)]
pub(crate) fn values(xml: &str, tag: &str) -> Vec<String> {
    sections(xml, tag).into_iter().map(decode).collect()
}

/// The first `<tag>` element's text.
pub(crate) fn value(xml: &str, tag: &str) -> Option<String> {
    sections(xml, tag).into_iter().next().map(decode)
}

/// The raw inner XML of each `<tag>` element. Self-closing elements give "".
pub(crate) fn sections<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(first) = after.chars().next() else {
            break;
        };
        if first != '>' && first != ' ' && first != '/' {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        if after[..gt].ends_with('/') {
            out.push("");
            rest = &after[gt + 1..];
            continue;
        }
        let body = &after[gt + 1..];
        let Some(end) = body.find(&close) else { break };
        out.push(&body[..end]);
        rest = &body[end + close.len()..];
    }
    out
}

pub(crate) fn decode(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub(crate) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_list_blobs_page() {
        let xml = r#"<?xml version="1.0"?><EnumerationResults><Blobs><Blob><Name>a &amp; b.txt</Name><Properties><Content-Length>3</Content-Length></Properties></Blob><BlobPrefix><Name>dir/</Name></BlobPrefix></Blobs><NextMarker /></EnumerationResults>"#;
        let blobs = sections(xml, "Blob");
        assert_eq!(blobs.len(), 1);
        assert_eq!(value(blobs[0], "Name").unwrap(), "a & b.txt");
        assert_eq!(values(xml, "BlobPrefix").len(), 1);
        assert_eq!(value(xml, "NextMarker").unwrap(), "");
    }
}
