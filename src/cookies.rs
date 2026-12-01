use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

pub const MAX_COOKIE_BYTES: usize = 128 * 1024;

#[derive(Clone)]
pub struct YouTubeCookies(PathBuf);

impl YouTubeCookies {
    pub fn new(data: &Path) -> Self {
        Self(data.join("youtube-cookies.txt"))
    }

    pub async fn imported(&self) -> io::Result<bool> {
        match tokio::fs::symlink_metadata(&self.0).await {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub async fn save(&self, contents: String) -> anyhow::Result<()> {
        let path = self.0.clone();
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            let mut staged = NamedTempFile::new_in(path.parent().expect("cookie directory"))?;
            staged.write_all(contents.as_bytes())?;
            staged.as_file().sync_all()?;
            staged.persist(path)?;
            Ok(())
        })
        .await??;
        Ok(())
    }

    pub async fn remove(&self) -> io::Result<()> {
        match tokio::fs::remove_file(&self.0).await {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub async fn snapshot(&self) -> anyhow::Result<Option<NamedTempFile>> {
        if !self.imported().await? {
            return Ok(None);
        }
        let path = self.0.clone();
        Ok(tokio::task::spawn_blocking(move || -> io::Result<_> {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            let mut copy = NamedTempFile::new_in(path.parent().expect("cookie directory"))?;
            let bytes = io::copy(&mut file.take(MAX_COOKIE_BYTES as u64 + 1), &mut copy)?;
            if bytes > MAX_COOKIE_BYTES as u64 {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "YouTube cookies file is too large",
                ));
            }
            Ok(Some(copy))
        })
        .await??)
    }
}

pub fn normalize(contents: &[u8]) -> Option<String> {
    if contents.len() > MAX_COOKIE_BYTES {
        return None;
    }
    let input = std::str::from_utf8(contents)
        .ok()?
        .trim_start_matches('\u{feff}');
    let mut lines = input.lines();
    if !matches!(
        lines.next(),
        Some("# HTTP Cookie File" | "# Netscape HTTP Cookie File")
    ) {
        return None;
    }

    let mut output = String::from("# Netscape HTTP Cookie File\n");
    let mut usable = false;
    for line in lines {
        let cookie = if let Some(http_only) = line.strip_prefix("#HttpOnly_") {
            http_only
        } else if line.starts_with('#') || line.is_empty() {
            continue;
        } else {
            line
        };
        let mut fields = cookie.split('\t');
        let (
            Some(domain),
            Some(subdomains),
            Some(path),
            Some(secure),
            Some(expires),
            Some(name),
            Some(_),
            None,
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return None;
        };
        let host = domain.strip_prefix('.').unwrap_or(domain);
        if (host != "youtube.com" && !host.ends_with(".youtube.com"))
            || host.starts_with('.')
            || !host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
            || !matches!(subdomains, "TRUE" | "FALSE")
            || domain.starts_with('.') != (subdomains == "TRUE")
            || !path.starts_with('/')
            || !matches!(secure, "TRUE" | "FALSE")
            || (!expires.is_empty() && expires.parse::<u64>().is_err())
            || name.is_empty()
            || cookie.chars().any(|ch| ch.is_control() && ch != '\t')
        {
            return None;
        }
        usable |= matches!(
            domain,
            ".youtube.com" | "www.youtube.com" | ".www.youtube.com"
        );
        output.push_str(line);
        output.push('\n');
    }
    usable.then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOKIE: &str = "# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tTEST\tsynthetic-value\n";

    #[tokio::test]
    async fn stores_and_removes_a_private_cookie_file_without_reusing_writes() -> anyhow::Result<()>
    {
        let temp = tempfile::tempdir()?;
        let cookies = YouTubeCookies::new(temp.path());
        assert!(cookies.snapshot().await?.is_none());
        let contents =
            normalize(COOKIE.replace('\n', "\r\n").as_bytes()).expect("valid Windows export");
        assert_eq!(contents, COOKIE);
        cookies.save(contents).await?;
        assert!(cookies.imported().await?);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&cookies.0)?.permissions().mode() & 0o777,
                0o600
            );
        }
        let snapshot = cookies.snapshot().await?.expect("imported cookies");
        std::fs::write(snapshot.path(), b"yt-dlp writes to its cookie jar")?;
        assert_eq!(std::fs::read_to_string(&cookies.0)?, COOKIE);
        cookies.remove().await?;
        assert!(cookies.snapshot().await?.is_none());
        Ok(())
    }

    #[test]
    fn rejects_unrelated_domains_and_invalid_exports() {
        for invalid in [
            COOKIE.replace(".youtube.com", ".accounts.google.com"),
            COOKIE
                .replace(".youtube.com", "music.youtube.com")
                .replace("TRUE\t/", "FALSE\t/"),
            COOKIE.replace(".youtube.com", ".notyoutube.com"),
            COOKIE.replace("\tTRUE\t0\t", "\tTRUE\tbogus\t"),
            "TEST=synthetic-value".to_owned(),
        ] {
            assert!(normalize(invalid.as_bytes()).is_none());
        }
        assert!(normalize(&vec![b' '; MAX_COOKIE_BYTES + 1]).is_none());
    }
}
