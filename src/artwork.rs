use crate::pe_icon;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ASSET_BASE_URL: &str = "https://shared.fastly.steamstatic.com/store_item_assets/";
const COMMUNITY_ICON_BASE_URL: &str =
    "https://cdn.fastly.steamstatic.com/steamcommunity/public/images/apps/";

#[derive(Default)]
pub struct ArtworkOptions {
    pub steam_appid: Option<u32>,
    pub cover: Option<String>,
    pub wide: Option<String>,
    pub hero: Option<String>,
    pub logo: Option<String>,
    pub icon: Option<String>,
    pub fetch_steam: bool,
    pub force: bool,
}

pub struct GameArtContext<'a> {
    pub app_name: &'a str,
    pub slug: &'a str,
    pub exe_path: Option<&'a Path>,
    pub heroic_config: &'a Path,
    pub heroic_cached_icon: Option<&'a Path>,
}

#[derive(Default)]
pub struct SteamAssets {
    pub appid: u32,
    pub name: String,
    pub cover_urls: Vec<String>,
    pub wide_urls: Vec<String>,
    pub hero_urls: Vec<String>,
    pub logo_urls: Vec<String>,
    pub community_icon_url: Option<String>,
}

#[derive(Default)]
struct EpicArtUrls {
    cover_url: Option<String>,
    wide_url: Option<String>,
}

#[derive(Deserialize)]
struct StoreSearchResponse {
    #[serde(default)]
    items: Vec<StoreSearchItem>,
}

#[derive(Deserialize)]
struct StoreSearchItem {
    id: u32,
    name: String,
}

#[derive(Deserialize)]
struct BrowseResponse {
    response: BrowseInner,
}

#[derive(Deserialize)]
struct BrowseInner {
    #[serde(default)]
    store_items: Vec<BrowseStoreItem>,
}

#[derive(Deserialize)]
struct BrowseStoreItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    assets: Option<BrowseAssets>,
}

#[derive(Deserialize)]
struct BrowseAssets {
    asset_url_format: Option<String>,
    header: Option<String>,
    header_2x: Option<String>,
    library_capsule: Option<String>,
    library_capsule_2x: Option<String>,
    library_hero: Option<String>,
    library_hero_2x: Option<String>,
    community_icon: Option<String>,
}

#[derive(Deserialize)]
struct EpicMetadataFile {
    #[serde(default)]
    metadata: Option<EpicMetadataInner>,
}

#[derive(Deserialize)]
struct EpicMetadataInner {
    #[serde(rename = "keyImages", default)]
    key_images: Vec<EpicKeyImage>,
}

#[derive(Deserialize)]
struct EpicKeyImage {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: String,
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent("heroic-to-steam/0.2")
        .build()
        .into()
}

pub fn lookup_steam_assets(
    title: &str,
    explicit_appid: Option<u32>,
) -> Result<Option<SteamAssets>> {
    let agent = http_agent();
    let appid = match explicit_appid {
        Some(id) => id,
        None => match search_steam_appid(&agent, title)? {
            Some(id) => id,
            None => return Ok(None),
        },
    };
    fetch_steam_assets(&agent, appid).map(Some)
}

fn search_steam_appid(agent: &ureq::Agent, title: &str) -> Result<Option<u32>> {
    let url = format!(
        "https://store.steampowered.com/api/storesearch/?term={}&l=english&cc=US",
        url_encode_query(title)
    );
    let resp: StoreSearchResponse = agent
        .get(&url)
        .call()
        .context("Querying Steam Store search")?
        .body_mut()
        .read_json()
        .context("Parsing Steam Store search response")?;
    Ok(pick_best_steam_match(title, &resp.items).map(|item| item.id))
}

fn pick_best_steam_match<'a>(
    query: &str,
    items: &'a [StoreSearchItem],
) -> Option<&'a StoreSearchItem> {
    let norm_query = normalize_title(query);
    if norm_query.is_empty() {
        return None;
    }

    // 1. Exact normalized match.
    if let Some(item) = items
        .iter()
        .find(|item| normalize_title(&item.name) == norm_query)
    {
        return Some(item);
    }

    // 2. Prefix match on word boundary, ignoring soundtracks/demos/DLC unless queried.
    let noise = ["soundtrack", "demo", "dlc", "pack", "artbook", "ost"];
    let query_has_noise = noise.iter().any(|w| norm_query.contains(w));
    items.iter().find(|item| {
        let norm_name = normalize_title(&item.name);
        let is_noisy = !query_has_noise && noise.iter().any(|w| norm_name.contains(w));
        !is_noisy
            && (norm_name.starts_with(&format!("{norm_query} "))
                || norm_query.starts_with(&format!("{norm_name} ")))
    })
}

fn normalize_title(value: &str) -> String {
    let mut out = String::new();
    let mut last_space = true;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_space = false;
        } else if !last_space && (ch.is_whitespace() || matches!(ch, '-' | ':' | '_' | '/')) {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

fn fetch_steam_assets(agent: &ureq::Agent, appid: u32) -> Result<SteamAssets> {
    let input_json = format!(
        r#"{{"ids":[{{"appid":{appid}}}],"context":{{"language":"english","country_code":"US"}},"data_request":{{"include_assets":true,"include_basic_info":true}}}}"#
    );
    let url = format!(
        "https://api.steampowered.com/IStoreBrowseService/GetItems/v1/?input_json={}",
        url_encode_query(&input_json)
    );
    let parsed: BrowseResponse = agent
        .get(&url)
        .call()
        .with_context(|| format!("Querying Steam assets for appid {appid}"))?
        .body_mut()
        .read_json()
        .context("Parsing Steam IStoreBrowseService response")?;

    let item = parsed.response.store_items.into_iter().next();
    let name = item
        .as_ref()
        .map(|i| i.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("Steam app {appid}"));
    let assets = item.and_then(|i| i.assets);

    let format_url = |fmt: Option<&str>, file: &str| -> String {
        if let Some(fmt) = fmt {
            format!("{ASSET_BASE_URL}{}", fmt.replace("${FILENAME}", file))
        } else {
            format!("{ASSET_BASE_URL}steam/apps/{appid}/{file}")
        }
    };

    let fmt = assets.as_ref().and_then(|a| a.asset_url_format.as_deref());
    let mut cover_urls = Vec::new();
    let mut wide_urls = Vec::new();
    let mut hero_urls = Vec::new();
    let mut logo_urls = Vec::new();
    let mut community_icon_url = None;

    if let Some(a) = &assets {
        if let Some(f) = &a.library_capsule_2x {
            cover_urls.push(format_url(fmt, f));
        }
        if let Some(f) = &a.library_capsule {
            cover_urls.push(format_url(fmt, f));
        }
        if let Some(f) = &a.header_2x {
            wide_urls.push(format_url(fmt, f));
        }
        if let Some(f) = &a.header {
            wide_urls.push(format_url(fmt, f));
        }
        if let Some(f) = &a.library_hero_2x {
            hero_urls.push(format_url(fmt, f));
        }
        if let Some(f) = &a.library_hero {
            hero_urls.push(format_url(fmt, f));
        }
        if let Some(hash) = &a.community_icon
            && !hash.is_empty()
        {
            community_icon_url = Some(format!("{COMMUNITY_ICON_BASE_URL}{appid}/{hash}.jpg"));
        }
    }

    // Fallbacks to standard Steam asset filenames when omitted from API fields.
    push_unique(&mut cover_urls, format_url(fmt, "library_600x900_2x.jpg"));
    push_unique(&mut cover_urls, format_url(fmt, "library_600x900.jpg"));
    push_unique(&mut wide_urls, format_url(fmt, "header.jpg"));
    push_unique(&mut hero_urls, format_url(fmt, "library_hero_2x.jpg"));
    push_unique(&mut hero_urls, format_url(fmt, "library_hero.jpg"));
    push_unique(&mut logo_urls, format_url(fmt, "logo_2x.png"));
    push_unique(&mut logo_urls, format_url(fmt, "logo.png"));
    push_unique(
        &mut logo_urls,
        format!("{ASSET_BASE_URL}steam/apps/{appid}/logo.png"),
    );

    Ok(SteamAssets {
        appid,
        name,
        cover_urls,
        wide_urls,
        hero_urls,
        logo_urls,
        community_icon_url,
    })
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn load_epic_art_urls(heroic_config: &Path, app_name: &str) -> EpicArtUrls {
    let path = heroic_config
        .join("legendaryConfig/legendary/metadata")
        .join(format!("{app_name}.json"));
    let Ok(file) = fs::File::open(path) else {
        return EpicArtUrls::default();
    };
    let Ok(parsed): Result<EpicMetadataFile, _> = serde_json::from_reader(file) else {
        return EpicArtUrls::default();
    };
    let mut urls = EpicArtUrls::default();
    if let Some(meta) = parsed.metadata {
        for image in meta.key_images {
            if image.url.is_empty() {
                continue;
            }
            match image.kind.as_str() {
                "DieselGameBoxTall" if urls.cover_url.is_none() => {
                    urls.cover_url = Some(image.url);
                }
                "DieselGameBox" if urls.wide_url.is_none() => {
                    urls.wide_url = Some(image.url);
                }
                _ => {}
            }
        }
    }
    urls
}

/// Prepare a 256x256 PNG icon and install it into `~/.local/share/icons/hicolor/256x256/apps/<slug>.png`.
/// Returns `(icon_path, png_bytes)` if an icon was installed or already existed.
pub fn prepare_hicolor_icon(
    data_dir: &Path,
    ctx: &GameArtContext<'_>,
    steam: Option<&SteamAssets>,
    opts: &ArtworkOptions,
) -> Result<Option<(PathBuf, Vec<u8>)>> {
    let icon_dir = data_dir.join("icons/hicolor/256x256/apps");
    let icon_path = icon_dir.join(format!("{}.png", ctx.slug));
    let overwrite = opts.force || opts.icon.is_some();

    if !overwrite && icon_path.is_file() {
        let existing = fs::read(&icon_path)?;
        return Ok(Some((icon_path, existing)));
    }

    let png = resolve_icon_png(ctx, steam, opts)?;
    let Some((png_bytes, source_desc)) = png else {
        return Ok(None);
    };

    write_atomic(&icon_path, &png_bytes, true)?;
    println!(
        "  icon (desktop): {} (from {source_desc})",
        icon_path.display()
    );
    Ok(Some((icon_path, png_bytes)))
}

fn resolve_icon_png(
    ctx: &GameArtContext<'_>,
    steam: Option<&SteamAssets>,
    opts: &ArtworkOptions,
) -> Result<Option<(Vec<u8>, &'static str)>> {
    let agent = http_agent();

    if let Some(custom) = &opts.icon {
        let raw = load_source(&agent, custom)
            .with_context(|| format!("Loading custom icon from {custom}"))?;
        let png = pe_icon::normalize_icon_to_png(&raw)?;
        return Ok(Some((png, "custom --icon")));
    }

    if let Some(exe) = ctx.exe_path
        && exe.is_file()
    {
        match pe_icon::extract_icon_png(exe) {
            Ok(Some(png)) => return Ok(Some((png, "game executable"))),
            Ok(None) => {}
            Err(err) => eprintln!(
                "  note: could not extract icon from {}: {err:#}",
                exe.display()
            ),
        }
    }

    if let Some(url) = steam.and_then(|s| s.community_icon_url.as_deref())
        && let Ok(raw) = download_image(&agent, url)
        && let Ok(png) = pe_icon::normalize_icon_to_png(&raw)
    {
        return Ok(Some((png, "Steam community icon")));
    }

    if let Some(cached) = ctx.heroic_cached_icon
        && let Ok(raw) = fs::read(cached)
        && let Ok(png) = pe_icon::normalize_icon_to_png(&raw)
    {
        return Ok(Some((png, "Heroic cached cover")));
    }

    Ok(None)
}

pub fn install_steam_grid(
    steam_user_config: &Path,
    shortcut_id: u32,
    ctx: &GameArtContext<'_>,
    steam: Option<&SteamAssets>,
    icon_png: Option<&[u8]>,
    opts: &ArtworkOptions,
) -> Result<()> {
    let grid = steam_user_config.join("grid");
    fs::create_dir_all(&grid)?;
    let agent = http_agent();
    let epic = load_epic_art_urls(ctx.heroic_config, ctx.app_name);

    // 1. Portrait cover: <id>p.<ext>
    install_slot(
        &agent,
        &grid,
        &format!("{shortcut_id}p"),
        "cover (portrait)",
        opts.cover.as_deref(),
        steam.map(|s| s.cover_urls.as_slice()).unwrap_or(&[]),
        ctx.heroic_cached_icon,
        epic.cover_url.as_deref(),
        opts.force,
    )?;

    // 2. Landscape capsule: <id>.<ext>
    install_slot(
        &agent,
        &grid,
        &format!("{shortcut_id}"),
        "wide capsule",
        opts.wide.as_deref(),
        steam.map(|s| s.wide_urls.as_slice()).unwrap_or(&[]),
        None,
        epic.wide_url.as_deref(),
        opts.force,
    )?;

    // 3. Library hero / wallpaper: <id>_hero.<ext>
    install_slot(
        &agent,
        &grid,
        &format!("{shortcut_id}_hero"),
        "hero (wallpaper)",
        opts.hero.as_deref(),
        steam.map(|s| s.hero_urls.as_slice()).unwrap_or(&[]),
        None,
        epic.wide_url.as_deref(),
        opts.force,
    )?;

    // 4. Library logo: <id>_logo.<ext>
    install_slot(
        &agent,
        &grid,
        &format!("{shortcut_id}_logo"),
        "logo",
        opts.logo.as_deref(),
        steam.map(|s| s.logo_urls.as_slice()).unwrap_or(&[]),
        None,
        None,
        opts.force,
    )?;

    // 5. Steam grid icon: <id>_icon.png
    let icon_prefix = format!("{shortcut_id}_icon");
    let overwrite_icon = opts.force || opts.icon.is_some();
    if let Some(png) = icon_png {
        if overwrite_icon || find_existing_slot(&grid, &icon_prefix).is_none() {
            remove_other_extensions(&grid, &icon_prefix, "png")?;
            let target = grid.join(format!("{icon_prefix}.png"));
            write_atomic(&target, png, true)?;
            println!("  icon (Steam): {}", target.display());
        } else {
            println!("  icon (Steam): kept existing (use --force to overwrite)");
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn install_slot(
    agent: &ureq::Agent,
    grid: &Path,
    prefix: &str,
    label: &str,
    custom: Option<&str>,
    steam_urls: &[String],
    local_fallback: Option<&Path>,
    epic_url: Option<&str>,
    force: bool,
) -> Result<()> {
    let overwrite = force || custom.is_some();
    if !overwrite && let Some(existing) = find_existing_slot(grid, prefix) {
        println!(
            "  {label}: kept existing {} (use --force to overwrite)",
            existing.file_name().unwrap_or_default().to_string_lossy()
        );
        return Ok(());
    }

    let fetched: Option<(Vec<u8>, &'static str)> = if let Some(src) = custom {
        let bytes = load_source(agent, src)
            .with_context(|| format!("Loading custom {label} from {src}"))?;
        Some((bytes, "custom"))
    } else if let Some(bytes) = first_working_download(agent, steam_urls) {
        Some((bytes, "Steam"))
    } else if let Some(path) = local_fallback
        && let Ok(bytes) = fs::read(path)
    {
        Some((bytes, "Heroic cache"))
    } else if let Some(url) = epic_url
        && let Ok(bytes) = download_image(agent, url)
    {
        Some((bytes, "Epic CDN"))
    } else {
        None
    };

    let Some((bytes, source)) = fetched else {
        println!("  {label}: none found");
        return Ok(());
    };

    let ext = sniff_image_ext(&bytes)
        .with_context(|| format!("Unrecognized image format for {label} (from {source})"))?;
    remove_other_extensions(grid, prefix, ext)?;
    let target = grid.join(format!("{prefix}.{ext}"));
    write_atomic(&target, &bytes, true)?;
    println!("  {label}: {} (from {source})", target.display());
    Ok(())
}

fn find_existing_slot(grid: &Path, prefix: &str) -> Option<PathBuf> {
    ["png", "jpg", "jpeg", "webp"]
        .into_iter()
        .map(|ext| grid.join(format!("{prefix}.{ext}")))
        .find(|p| p.is_file())
}

fn remove_other_extensions(grid: &Path, prefix: &str, keep_ext: &str) -> Result<()> {
    for ext in ["png", "jpg", "jpeg", "webp"] {
        if ext == keep_ext {
            continue;
        }
        let path = grid.join(format!("{prefix}.{ext}"));
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

fn load_source(agent: &ureq::Agent, src: &str) -> Result<Vec<u8>> {
    if src.starts_with("http://") || src.starts_with("https://") {
        download_image(agent, src)
    } else {
        fs::read(src).with_context(|| format!("Reading {src}"))
    }
}

fn first_working_download(agent: &ureq::Agent, urls: &[String]) -> Option<Vec<u8>> {
    for url in urls {
        if let Ok(bytes) = download_image(agent, url) {
            return Some(bytes);
        }
    }
    None
}

fn download_image(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>> {
    let mut resp = agent
        .get(url)
        .call()
        .with_context(|| format!("Downloading {url}"))?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_vec()
        .with_context(|| format!("Reading body from {url}"))?;
    if sniff_image_ext(&bytes).is_none() {
        bail!("Response from {url} is not a supported image");
    }
    Ok(bytes)
}

pub fn sniff_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("Path has no parent directory: {}", path.display()))?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    if overwrite {
        tmp.persist(path)?;
    } else {
        match tmp.persist_noclobber(path) {
            Ok(_) => {}
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn url_encode_query(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(out, "%{byte:02X}").expect("writing to String");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_exact_steam_title_over_dlc_and_sequels() {
        let items = vec![
            StoreSearchItem {
                id: 1843490,
                name: "DEATHLOOP Deluxe Pack".into(),
            },
            StoreSearchItem {
                id: 1252330,
                name: "DEATHLOOP".into(),
            },
            StoreSearchItem {
                id: 4015010,
                name: "DEATHLOOP 4 YOU".into(),
            },
        ];
        assert_eq!(
            pick_best_steam_match("DEATHLOOP", &items).map(|i| i.id),
            Some(1252330)
        );
        assert_eq!(
            pick_best_steam_match("deathloop", &items).map(|i| i.id),
            Some(1252330)
        );
    }

    #[test]
    fn sniffs_common_image_formats() {
        assert_eq!(sniff_image_ext(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(sniff_image_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff_image_ext(b"RIFF1234WEBPdata"), Some("webp"));
        assert_eq!(sniff_image_ext(b"<html>404</html>"), None);
    }
}
