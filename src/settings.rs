use std::path::PathBuf;

use anyhow::{Context, Result, bail};

pub const DEFAULT_LAYOUT: &str = "{artist}/{album}/{song}";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioFormat {
    #[default]
    Original,
    Mp3,
    M4a,
    Flac,
    Opus,
}

impl AudioFormat {
    pub const ALL: [Self; 5] = [Self::Original, Self::Mp3, Self::M4a, Self::Flac, Self::Opus];
    pub const CONVERSIONS: [Self; 4] = [Self::Mp3, Self::M4a, Self::Flac, Self::Opus];

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Flac => "flac",
            Self::Opus => "opus",
        }
    }

    pub fn label(self) -> String {
        if self == Self::Original {
            "Original".into()
        } else {
            self.extension().to_ascii_uppercase()
        }
    }
}

#[derive(Clone, Copy)]
pub struct SidecarSettings {
    pub cover: bool,
    pub lyrics: bool,
}

impl Default for SidecarSettings {
    fn default() -> Self {
        Self {
            cover: true,
            lyrics: true,
        }
    }
}

#[derive(Clone)]
pub struct DownloadSettings {
    pub format: AudioFormat,
    pub layout: String,
    pub sidecars: SidecarSettings,
}

impl DownloadSettings {
    pub fn new(format: &str, layout: String) -> Result<Self> {
        let format = AudioFormat::ALL
            .into_iter()
            .find(|candidate| candidate.extension() == format)
            .context("Choose a supported audio format.")?;
        let layout = layout.trim().to_owned();
        if layout.len() > 512 {
            bail!("Use a folder layout of 512 characters or fewer.");
        }
        render_layout(&layout, "Artist", "Album", "Song", 1)?;
        Ok(Self {
            format,
            layout,
            sidecars: SidecarSettings::default(),
        })
    }
}

fn clean(value: &str) -> String {
    let mut safe = String::new();
    for c in value.chars().map(|c| {
        if c.is_control() || matches!(c, '/' | '\\') {
            '_'
        } else {
            c
        }
    }) {
        if safe.len() + c.len_utf8() > 120 {
            break;
        }
        safe.push(c);
    }
    let safe = safe.trim_matches(['.', ' ']);
    if safe.is_empty() {
        "_".into()
    } else {
        safe.into()
    }
}

pub fn render_layout(
    mut layout: &str,
    artist: &str,
    album: &str,
    title: &str,
    number: u32,
) -> Result<PathBuf> {
    let mut result = String::new();
    let mut song = false;
    while let Some((literal, rest)) = layout.split_once('{') {
        if literal.contains('}') {
            bail!("Unmatched closing brace in folder layout");
        }
        result.push_str(literal);
        let (field, tail) = rest
            .split_once('}')
            .context("Unclosed MUSIC_LAYOUT field")?;
        let value = match field {
            "artist" => clean(artist),
            "album" => clean(album),
            "song" => {
                song = true;
                clean(title)
            }
            "track" => format!("{number:02}"),
            _ => bail!("Unknown MUSIC_LAYOUT field: {field}"),
        };
        result.push_str(&value);
        layout = tail;
    }
    if layout.contains('}') {
        bail!("Unmatched closing brace in folder layout");
    }
    result.push_str(layout);
    if !song
        || result.contains('\\')
        || result.split('/').any(|part| {
            part.is_empty()
                || [".", ".."].contains(&part)
                || part.len() > 250
                || part.chars().any(char::is_control)
        })
    {
        bail!("MUSIC_LAYOUT must contain {{song}} and stay inside the music directory");
    }
    Ok(result.into())
}
