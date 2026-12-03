use percent_encoding::percent_decode_str;
use url::Url;

pub const BASE: &str = "https://music.youtube.com";
pub const INVALID: &str =
    "Use a YouTube Music artist handle, artist channel, or official album link.";

#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    Artist(String),
    Handle(String),
    Album(String),
    Playlist(String),
}

fn token(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn channel(id: &str) -> bool {
    id.starts_with("UC") && id.len() == 24 && token(id)
}

pub fn album(id: &str) -> bool {
    id.starts_with("MPRE") && id.len() > 4 && id.len() <= 128 && token(id)
}

pub fn video(id: &str) -> bool {
    id.len() == 11 && token(id)
}

pub fn song_link(input: &str) -> Option<String> {
    let url = Url::parse(input.trim()).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let id = match (url.host_str()?, url.path()) {
        ("music.youtube.com" | "www.youtube.com" | "youtube.com" | "m.youtube.com", "/watch") => {
            let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
            let (_, id) = ids.next()?;
            if ids.next().is_some() {
                return None;
            }
            id.into_owned()
        }
        ("youtu.be", path) => path.strip_prefix('/')?.to_owned(),
        _ => return None,
    };
    video(&id).then_some(id)
}

pub fn download_source(input: &str) -> Result<Source, &'static str> {
    if let Ok(source) = Source::parse(input) {
        return Ok(source);
    }
    let mut url = Url::parse(input.trim()).map_err(|_| INVALID)?;
    if !matches!(
        url.host_str(),
        Some("www.youtube.com" | "youtube.com" | "m.youtube.com")
    ) {
        return Err(INVALID);
    }
    url.set_host(Some("music.youtube.com"))
        .map_err(|_| INVALID)?;
    Source::parse(url.as_str())
}

impl Source {
    pub fn parse(input: &str) -> Result<Self, &'static str> {
        let input = input.trim().replacen("https\\://", "https://", 1);
        let url = Url::parse(&input).map_err(|_| INVALID)?;
        if url.scheme() != "https"
            || url.host_str() != Some("music.youtube.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return Err(INVALID);
        }

        let path = url.path().trim_end_matches('/');
        if let Some(encoded) = path.strip_prefix("/@") {
            let handle = percent_decode_str(encoded)
                .decode_utf8()
                .map_err(|_| INVALID)?;
            if !(1..=30).contains(&handle.chars().count())
                || handle.chars().any(|c| {
                    c.is_whitespace()
                        || c.is_control()
                        || matches!(c, '/' | '\\' | '?' | '#' | '@' | '%' | '&' | ':')
                })
            {
                return Err(INVALID);
            }
            let mut canonical = Url::parse(BASE).expect("valid base URL");
            canonical.set_path(&format!("/@{handle}"));
            return Ok(Self::Handle(canonical.to_string()));
        }
        if let Some(id) = path
            .strip_prefix("/channel/")
            .or_else(|| path.strip_prefix("/browse/"))
            && channel(id)
        {
            return Ok(Self::Artist(id.into()));
        }
        if let Some(id) = path.strip_prefix("/browse/")
            && album(id)
        {
            return Ok(Self::Album(id.into()));
        }
        if path == "/playlist" {
            let mut lists = url.query_pairs().filter(|(key, _)| key == "list");
            if let Some((_, id)) = lists.next()
                && lists.next().is_none()
                && id.starts_with("OLAK5uy_")
                && id.len() > 8
                && id.len() <= 128
                && token(&id)
            {
                return Ok(Self::Playlist(id.into_owned()));
            }
        }
        Err(INVALID)
    }

    pub fn url(&self) -> String {
        match self {
            Self::Handle(url) => url.clone(),
            Self::Artist(id) => format!("{BASE}/channel/{id}"),
            Self::Album(id) => format!("{BASE}/browse/{id}"),
            Self::Playlist(id) => format!("{BASE}/playlist?list={id}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_both_pasted_handle_forms() {
        for (input, expected) in [
            (
                "https\\://music.youtube.com/@Chenomio\u{a0}",
                "https://music.youtube.com/@Chenomio",
            ),
            (
                "https://music.youtube.com/@chenomio?si=TxEqfXGSYU7DzbJB&drli=1",
                "https://music.youtube.com/@chenomio",
            ),
        ] {
            assert_eq!(Source::parse(input), Ok(Source::Handle(expected.into())));
        }
    }

    #[test]
    fn rejects_unrelated_or_ambiguous_links() {
        for url in [
            "https://example.com/@Chenomio",
            "https://music.youtube.com/@Chenomio/videos",
            "https://music.youtube.com/@abc%2Fdef",
            "https://music.youtube.com/channel/UCshort",
            "https://music.youtube.com/playlist?list=OLAK5uy_example&list=PLpersonal",
        ] {
            assert!(Source::parse(url).is_err(), "{url}");
        }
    }

    #[test]
    fn direct_links_pick_exact_videos_or_official_catalogs() {
        for input in [
            "https://music.youtube.com/watch?v=abcdefghijk&list=RDAMVMabcdefghijk",
            "https://www.youtube.com/watch?v=abcdefghijk",
            "https://youtu.be/abcdefghijk?si=share",
        ] {
            assert_eq!(song_link(input).as_deref(), Some("abcdefghijk"));
        }
        assert!(song_link("https://www.youtube.com/watch?v=abcdefghijk&v=zyxwvutsrqp").is_none());
        assert!(song_link("https://youtube.com.example/watch?v=abcdefghijk").is_none());
        assert!(song_link("https://youtu.be/abcdefghijk/extra").is_none());
        assert!(download_source("https://www.youtube.com/@someartist").is_ok());
        assert!(download_source("https://www.youtube.com/playlist?list=PLwhatever").is_err());
    }
}
