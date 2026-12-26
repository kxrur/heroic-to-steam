use anyhow::{Context, Result, bail};
use std::io::ErrorKind;
use std::path::Path;
use std::{fs, str};

pub fn find(path: &Path, wrapper: &str, launch_uri: &str) -> Result<Option<u32>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    find_in(&data, wrapper, launch_uri).with_context(|| format!("Reading {}", path.display()))
}

fn find_in(mut data: &[u8], wrapper: &str, launch_uri: &str) -> Result<Option<u32>> {
    if take(&mut data, 1)? != [0] || string(&mut data)? != b"shortcuts" {
        bail!("Expected a Steam shortcuts object");
    }
    while let Some((kind, _)) = field(&mut data)? {
        if kind != 0 {
            bail!("Expected a shortcut object");
        }
        let mut id = None;
        let mut matching = false;
        while let Some((kind, key)) = field(&mut data)? {
            match (kind, key) {
                (1, b"ShortcutPath") => matching |= string(&mut data)? == wrapper.as_bytes(),
                (1, b"LaunchOptions") => {
                    // The URI is one argument, so a different game ID cannot match as a prefix.
                    matching |= str::from_utf8(string(&mut data)?)?
                        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
                        .any(|arg| arg == launch_uri);
                }
                (2, b"appid") => id = Some(u32::from_le_bytes(take(&mut data, 4)?.try_into()?)),
                _ => skip(&mut data, kind, 0)?,
            }
        }
        if matching {
            return Ok(Some(id.context("Matching shortcut has no application ID")?));
        }
    }
    Ok(None)
}

fn field<'a>(data: &mut &'a [u8]) -> Result<Option<(u8, &'a [u8])>> {
    let kind = take(data, 1)?[0];
    if kind == 8 {
        return Ok(None);
    }
    Ok(Some((kind, string(data)?)))
}

fn skip(data: &mut &[u8], kind: u8, depth: u8) -> Result<()> {
    match kind {
        0 if depth < 32 => {
            while let Some((kind, _)) = field(data)? {
                skip(data, kind, depth + 1)?;
            }
        }
        1 => {
            string(data)?;
        }
        2..=4 | 6 => {
            take(data, 4)?;
        }
        7 => {
            take(data, 8)?;
        }
        _ => bail!("Unsupported Steam shortcut field type {kind}"),
    }
    Ok(())
}

fn string<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let end = data
        .iter()
        .position(|&byte| byte == 0)
        .context("Unterminated VDF string")?;
    let (value, rest) = data.split_at(end);
    *data = &rest[1..];
    Ok(value)
}

fn take<'a>(data: &mut &'a [u8], size: usize) -> Result<&'a [u8]> {
    let (value, rest) = data.split_at_checked(size).context("Incomplete VDF data")?;
    *data = rest;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_launch_argument_and_wrapper_independently() -> Result<()> {
        let data = b"\x00shortcuts\0\x000\0\x02appid\0\x34\x12\0\0\x01ShortcutPath\0/game.desktop\0\x01LaunchOptions\0--no-gui \"heroic://launch?appName=abc&runner=legendary\"\0\x00tags\0\x010\0Favorite\0\x08\x08\x08\x08";
        let uri = "heroic://launch?appName=abc&runner=legendary";
        assert_eq!(find_in(data, "", uri)?, Some(0x1234));
        assert_eq!(find_in(data, "/game.desktop", "other")?, Some(0x1234));
        assert_eq!(find_in(data, "/other.desktop", "other")?, None);
        assert!(find_in(&data[..20], "/game.desktop", uri).is_err());
        Ok(())
    }
}
