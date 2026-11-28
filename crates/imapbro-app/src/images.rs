//! Pictures a message asks for from the internet.
//!
//! Nothing here runs until the user asks for a message's pictures: fetching
//! one tells whoever serves it that, when and from where the message was
//! opened. When it does run, it fetches only `http` and `https` addresses,
//! sends no cookies, and gives up on anything slow or large.

use std::time::Duration;

use gpui_kit::ImageFormat;

/// Most pictures fetched for one message.
const MAX_IMAGES: usize = 40;
/// Largest picture accepted.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

/// A picture that was fetched.
pub struct Fetched {
    /// The address as the message wrote it.
    pub url: String,
    pub format: ImageFormat,
    pub data: Vec<u8>,
}

/// The internet addresses of the pictures an HTML body shows, in order,
/// each once.
pub fn remote_image_urls(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut urls: Vec<String> = Vec::new();
    for (start, _) in lower.match_indices("<img") {
        let end = lower[start..]
            .find('>')
            .map_or(lower.len(), |end| start + end);
        let Some(url) = attribute(&html[start..end], &lower[start..end], "src") else {
            continue;
        };
        let url = url.replace("&amp;", "&");
        let scheme = url.to_ascii_lowercase();
        if (scheme.starts_with("http://") || scheme.starts_with("https://")) && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls
}

/// The value of an attribute inside one tag. `lower` is `tag` in lower case.
fn attribute(tag: &str, lower: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        // A whole attribute name, not the tail of another one (`data-src`).
        let before = lower[..at].chars().next_back();
        if !before.is_some_and(|character| character.is_whitespace()) {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => rest[1..].split(quote).next(),
            Some(_) => rest
                .split(|character: char| character.is_whitespace())
                .next(),
            None => None,
        };
        return value.map(|value| value.trim().to_owned());
    }
    None
}

/// The kind of picture, from what the server says or from how the data starts.
fn format_of(content_type: Option<&str>, data: &[u8]) -> Option<ImageFormat> {
    let declared = content_type.map(|kind| {
        kind.split(';')
            .next()
            .unwrap_or(kind)
            .trim()
            .to_ascii_lowercase()
    });
    match declared.as_deref() {
        Some("image/png") => return Some(ImageFormat::Png),
        Some("image/jpeg" | "image/jpg") => return Some(ImageFormat::Jpeg),
        Some("image/gif") => return Some(ImageFormat::Gif),
        Some("image/webp") => return Some(ImageFormat::Webp),
        Some("image/bmp") => return Some(ImageFormat::Bmp),
        Some("image/svg+xml") => return Some(ImageFormat::Svg),
        _ => {}
    }
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xFF, 0xD8, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', b'8', ..] => Some(ImageFormat::Gif),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(ImageFormat::Webp),
        [b'B', b'M', ..] => Some(ImageFormat::Bmp),
        _ => None,
    }
}

/// Fetches the pictures. Blocks; run it away from the window's thread.
/// Pictures that cannot be fetched are simply missing from the result.
pub fn fetch(urls: Vec<String>) -> Vec<Fetched> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(3)
        .build()
        .into();
    urls.into_iter()
        .take(MAX_IMAGES)
        .filter_map(|url| {
            let mut response = agent.get(&url).call().ok()?;
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let data = response
                .body_mut()
                .with_config()
                .limit(MAX_BYTES)
                .read_to_vec()
                .ok()?;
            let format = format_of(content_type.as_deref(), &data)?;
            Some(Fetched { url, format, data })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{format_of, remote_image_urls};
    use gpui_kit::ImageFormat;

    #[test]
    fn only_pictures_from_the_internet_are_listed() {
        let html = r#"<p><IMG alt="a" SRC="https://example.com/a.png?x=1&amp;y=2">
            <img src='http://example.com/b.gif'> <img src=https://example.com/c.jpg width=1>
            <img src="cid:logo@x"> <img src="data:image/png;base64,AAAA">
            <img data-src="https://example.com/lazy.png" alt="src=https://example.com/fake.png">
            <img src="https://example.com/a.png?x=1&amp;y=2">
            <a href="https://example.com/page"><img src="/relative.png"></a></p>"#;
        assert_eq!(
            remote_image_urls(html),
            vec![
                "https://example.com/a.png?x=1&y=2",
                "http://example.com/b.gif",
                "https://example.com/c.jpg",
            ]
        );
        assert!(remote_image_urls("<p>nema slika</p>").is_empty());
    }

    #[test]
    fn the_kind_of_picture_comes_from_the_server_or_from_the_data() {
        assert_eq!(
            format_of(Some("image/PNG; charset=binary"), b""),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            format_of(Some("application/octet-stream"), b"\x89PNG\r\n"),
            Some(ImageFormat::Png)
        );
        assert_eq!(format_of(None, b"GIF89a"), Some(ImageFormat::Gif));
        assert_eq!(
            format_of(None, b"\xFF\xD8\xFF\xE0"),
            Some(ImageFormat::Jpeg)
        );
        // A web page served where a picture should be is not a picture.
        assert_eq!(format_of(Some("text/html"), b"<html>"), None);
    }
}
