mod artwork;
mod pe_icon;
mod shortcuts;

use anyhow::{Context, Result, bail, ensure};
use artwork::{ArtworkOptions, GameArtContext};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const USAGE: &str = "\
Usage:
  heroic-to-steam list
  heroic-to-steam add <game title or ID> [options]
  heroic-to-steam customize <game title or ID> [options]

Options for add / customize:
  --steam-appid <id>      Steam Store AppID to fetch official artwork from
  --cover <path|url>      Custom portrait cover (<appid>p.<ext>)
  --wide <path|url>       Custom horizontal capsule (<appid>.<ext>)
  --hero <path|url>       Custom library background/wallpaper (<appid>_hero.<ext>)
  --logo <path|url>       Custom library logo (<appid>_logo.<ext>)
  --icon <path|url>       Custom icon (converted to 256x256 PNG for Steam & launcher)
  --no-fetch              Skip Steam Store artwork lookup (use local/Heroic assets only)
  --no-desktop            Skip creating the ~/.local/share/applications/<slug>.desktop shortcut
  --force                 Overwrite existing artwork, icon, and desktop shortcut";

#[derive(Deserialize)]
struct Game {
    title: String,
    app_name: String,
    install_path: PathBuf,
    #[serde(default)]
    executable: Option<String>,
}

struct CommandOptions {
    artwork: ArtworkOptions,
    create_desktop: bool,
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let home = PathBuf::from(env::var_os("HOME").context("HOME is unset")?);
    let data = xdg_dir("XDG_DATA_HOME", home.join(".local/share"));
    let config = xdg_dir("XDG_CONFIG_HOME", home.join(".config")).join("heroic");

    let Some((cmd, rest)) = args.split_first() else {
        bail!("{USAGE}");
    };

    match cmd.as_str() {
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
        }
        "list" => {
            ensure!(rest.is_empty(), "Unexpected arguments for list.\n{USAGE}");
            for game in games(&config)? {
                println!("{}\t{}", game.title, game.app_name);
            }
        }
        "add" | "customize" => {
            let (query, opts) = parse_game_command_args(rest)?;
            let game = find_installed_game(&config, &query)?;
            let import_if_missing = cmd == "add";
            sync_game(&game, &home, &data, &config, import_if_missing, &opts)?;
        }
        _ => bail!("Unknown command {cmd:?}.\n{USAGE}"),
    }
    Ok(())
}

fn parse_game_command_args(args: &[String]) -> Result<(String, CommandOptions)> {
    let mut query: Option<String> = None;
    let mut opts = CommandOptions {
        artwork: ArtworkOptions {
            fetch_steam: true,
            ..Default::default()
        },
        create_desktop: true,
    };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "--steam-appid" => {
                i += 1;
                let val = args.get(i).context("Missing value for --steam-appid")?;
                opts.artwork.steam_appid = Some(
                    val.parse::<u32>()
                        .with_context(|| format!("Invalid --steam-appid {val:?}"))?,
                );
            }
            "--cover" => {
                i += 1;
                opts.artwork.cover =
                    Some(args.get(i).context("Missing value for --cover")?.clone());
            }
            "--wide" => {
                i += 1;
                opts.artwork.wide = Some(args.get(i).context("Missing value for --wide")?.clone());
            }
            "--hero" | "--wallpaper" => {
                i += 1;
                opts.artwork.hero = Some(args.get(i).context("Missing value for --hero")?.clone());
            }
            "--logo" => {
                i += 1;
                opts.artwork.logo = Some(args.get(i).context("Missing value for --logo")?.clone());
            }
            "--icon" => {
                i += 1;
                opts.artwork.icon = Some(args.get(i).context("Missing value for --icon")?.clone());
            }
            "--no-fetch" => opts.artwork.fetch_steam = false,
            "--no-desktop" => opts.create_desktop = false,
            "--force" => opts.artwork.force = true,
            other if other.starts_with('-') => bail!("Unknown option {other:?}.\n{USAGE}"),
            positional => {
                ensure!(
                    query.is_none(),
                    "Unexpected extra argument {positional:?}.\n{USAGE}"
                );
                query = Some(positional.to_string());
            }
        }
        i += 1;
    }

    let query = query.context(format!("Missing game title or ID.\n{USAGE}"))?;
    Ok((query, opts))
}

fn find_installed_game(config: &Path, query: &str) -> Result<Game> {
    let games = games(config)?;
    let matches: Vec<_> = games
        .into_iter()
        .filter(|game| game.app_name == query || game.title.eq_ignore_ascii_case(query))
        .collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().unwrap()),
        0 => bail!("No installed Epic game matches {query:?}. Run heroic-to-steam list."),
        _ => bail!("Multiple games match {query:?}. Use the ID from heroic-to-steam list."),
    }
}

fn xdg_dir(variable: &str, fallback: PathBuf) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or(fallback)
}

fn games(config: &Path) -> Result<Vec<Game>> {
    let file = config.join("legendaryConfig/legendary/installed.json");
    let installed: BTreeMap<String, Game> = serde_json::from_reader(
        fs::File::open(&file).with_context(|| format!("Opening {}", file.display()))?,
    )
    .with_context(|| format!("Reading {}", file.display()))?;
    let mut games: Vec<_> = installed
        .into_values()
        .filter(|game| game.install_path.is_dir())
        .collect();
    games.sort_by_cached_key(|game| game.title.to_lowercase());
    Ok(games)
}

fn sync_game(
    game: &Game,
    home: &Path,
    data: &Path,
    config: &Path,
    import_if_missing: bool,
    opts: &CommandOptions,
) -> Result<()> {
    ensure!(
        !game.app_name.is_empty()
            && game
                .app_name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')),
        "Unsupported Epic app ID {:?}",
        game.app_name
    );
    let uri = format!("heroic://launch?appName={}&runner=legendary", game.app_name);
    let wrapper_dir = data.join("applications/heroic-steam-shortcuts");
    let wrapper = wrapper_dir.join(format!("legendary-{}.desktop", game.app_name));
    let wrapper_path = as_utf8(&wrapper)?;
    let slug = game_slug(&game.title, &game.app_name);
    let heroic_cached_icon = ["png", "jpg", "jpeg"]
        .into_iter()
        .map(|ext| {
            config
                .join("icons")
                .join(format!("{}.{ext}", game.app_name))
        })
        .find(|path| path.is_file());
    let exe_path = game
        .executable
        .as_deref()
        .map(|rel| game.install_path.join(rel.replace('\\', "/")));

    let steam_root = steam_root(home, data)?;
    let steam_user = steam_user_config(&steam_root)?;
    let shortcuts = steam_user.join("shortcuts.vdf");

    fs::create_dir_all(&wrapper_dir)?;
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(wrapper_dir.join(".heroic-to-steam.lock"))?;
    lock.try_lock()
        .context("Another heroic-to-steam operation is in progress")?;

    let existing_id = shortcuts::find(&shortcuts, wrapper_path, &uri)?;
    if existing_id.is_none() && !import_if_missing {
        bail!(
            "{} is not in Steam yet. Run `heroic-to-steam add {:?}` first.",
            game.title,
            game.title
        );
    }

    let steam_assets = if opts.artwork.fetch_steam || opts.artwork.steam_appid.is_some() {
        match artwork::lookup_steam_assets(&game.title, opts.artwork.steam_appid) {
            Ok(Some(assets)) => {
                println!(
                    "Matched Steam Store app {} ({}).",
                    assets.name, assets.appid
                );
                Some(assets)
            }
            Ok(None) => {
                println!(
                    "No exact Steam Store match for {} (pass --steam-appid <id> to specify one).",
                    game.title
                );
                None
            }
            Err(err) => {
                eprintln!("Could not query Steam Store artwork: {err:#}");
                None
            }
        }
    } else {
        None
    };

    let art_ctx = GameArtContext {
        app_name: &game.app_name,
        slug: &slug,
        exe_path: exe_path.as_deref(),
        heroic_config: config,
        heroic_cached_icon: heroic_cached_icon.as_deref(),
    };

    // Prepare the 256x256 PNG icon before importing into Steam so newly added shortcuts get
    // a clean square icon in shortcuts.vdf automatically.
    let prepared_icon =
        artwork::prepare_hicolor_icon(data, &art_ctx, steam_assets.as_ref(), &opts.artwork)?;
    let wrapper_icon = prepared_icon
        .as_ref()
        .map(|(p, _)| p.as_path())
        .or(heroic_cached_icon.as_deref());

    let steam = executable("steam")?;
    let shortcut_id = match existing_id {
        Some(id) => {
            println!("{} is already in Steam (shortcut {id}).", game.title);
            id
        }
        None => {
            let heroic = executable("heroic")?;
            let id = import_into_steam(
                game,
                home,
                &steam_root,
                &shortcuts,
                &wrapper,
                wrapper_path,
                &uri,
                wrapper_icon,
                &heroic,
                &steam,
            )?;
            println!("Added {} to Steam (shortcut {id}).", game.title);
            id
        }
    };

    println!("Configuring Steam artwork:");
    artwork::install_steam_grid(
        &steam_user,
        shortcut_id,
        &art_ctx,
        steam_assets.as_ref(),
        prepared_icon.as_ref().map(|(_, bytes)| bytes.as_slice()),
        &opts.artwork,
    )?;

    if opts.create_desktop {
        let desktop_path = install_desktop_shortcut(
            data,
            game,
            &slug,
            shortcut_id,
            &steam,
            wrapper_icon,
            opts.artwork.force,
        )?;
        println!("Desktop shortcut: {}", desktop_path.display());
        refresh_desktop_caches(data);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn import_into_steam(
    game: &Game,
    home: &Path,
    steam_root: &Path,
    shortcuts: &Path,
    wrapper: &Path,
    wrapper_path: &str,
    uri: &str,
    icon: Option<&Path>,
    heroic: &Path,
    steam: &Path,
) -> Result<u32> {
    let mut entry = format!(
        "[Desktop Entry]\nType=Application\nName={}\nExec={} --no-gui --no-sandbox {}\nPath={}\n",
        desktop_value(&game.title),
        desktop_arg(as_utf8(heroic)?),
        desktop_arg(uri),
        desktop_value(as_utf8(home)?),
    );
    if let Some(icon) = icon {
        entry.push_str(&format!("Icon={}\n", desktop_value(as_utf8(icon)?)));
    }
    entry.push_str("Terminal=false\nNoDisplay=true\n");
    artwork::write_atomic(wrapper, entry.as_bytes(), true)?;

    prepare_import_marker(steam_root)?;
    let mut client = Command::new(steam)
        .arg(format!(
            "steam://addnonsteamgame/{}",
            encode_path(wrapper_path)
        ))
        .spawn()
        .context("Sending the shortcut to Steam")?;

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(Some(id)) = shortcuts::find(shortcuts, wrapper_path, uri) {
            return Ok(id);
        }
        if let Some(status) = client.try_wait()? {
            ensure!(
                status.success(),
                "Steam exited with {status} while importing {}",
                game.title
            );
        }
        ensure!(
            Instant::now() < deadline,
            "Steam did not confirm the import. Check the Steam library for {}.",
            game.title
        );
        thread::sleep(Duration::from_millis(250));
    }
}

fn install_desktop_shortcut(
    data: &Path,
    game: &Game,
    slug: &str,
    shortcut_id: u32,
    steam: &Path,
    icon: Option<&Path>,
    force: bool,
) -> Result<PathBuf> {
    let apps_dir = data.join("applications");
    let path = apps_dir.join(format!("{slug}.desktop"));
    if !force && path.is_file() {
        return Ok(path);
    }

    let game_id = steam_shortcut_game_id(shortcut_id);
    let mut entry = format!(
        "[Desktop Entry]\nType=Application\nName={}\nComment=Launch {} through Steam\nExec={} steam://rungameid/{game_id}\n",
        desktop_value(&game.title),
        desktop_value(&game.title),
        desktop_arg(as_utf8(steam)?),
    );
    if let Some(icon) = icon {
        entry.push_str(&format!("Icon={}\n", desktop_value(as_utf8(icon)?)));
    }
    entry.push_str(&format!(
        "Terminal=false\nCategories=Game;\nStartupWMClass=steam_app_{shortcut_id}\n"
    ));

    artwork::write_atomic(&path, entry.as_bytes(), true)?;
    Ok(path)
}

fn refresh_desktop_caches(data: &Path) {
    if let Ok(cmd) = executable("update-desktop-database") {
        let _ = Command::new(cmd).arg(data.join("applications")).status();
    }
    if let Ok(cmd) = executable("gtk-update-icon-cache") {
        let _ = Command::new(cmd)
            .args(["-q", "-t", "-f"])
            .arg(data.join("icons/hicolor"))
            .status();
    }
}

fn steam_shortcut_game_id(shortcut_id: u32) -> u64 {
    (u64::from(shortcut_id) << 32) | 0x0200_0000
}

fn game_slug(title: &str, fallback_id: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        fallback_id.to_ascii_lowercase()
    } else {
        slug
    }
}

fn steam_root(home: &Path, data: &Path) -> Result<PathBuf> {
    [
        data.join("Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
    ]
    .into_iter()
    .find(|root| root.join("userdata").is_dir())
    .context("Could not find a native Steam installation")
}

fn steam_user_config(root: &Path) -> Result<PathBuf> {
    let mut profiles = Vec::new();
    for item in fs::read_dir(root.join("userdata"))? {
        let item = item?;
        let account = item
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok());
        let config = item.path().join("config");
        if account.is_some_and(|account| account != 0) && config.is_dir() {
            profiles.push(config);
        }
    }
    match profiles.as_slice() {
        [config] => Ok(config.clone()),
        [] => bail!("Sign into Steam first so it can create a local profile"),
        _ => bail!("Multiple local Steam profiles found. This version supports one profile."),
    }
}

fn prepare_import_marker(steam_root: &Path) -> Result<()> {
    // The URL handler reads its marker inside Steam's own /tmp.
    let launcher = steam_root
        .join("steamrt64/pv-runtime/steam-runtime-steamrt/bin/steam-runtime-launch-client");
    if launcher.is_file() {
        let output = Command::new(&launcher).arg("--list").output()?;
        ensure!(output.status.success(), "Could not query the Steam runtime");
        let services = String::from_utf8(output.stdout)?;
        let mut instances = services.lines().filter(|line| {
            line.strip_prefix(
                "--bus-name=com.steampowered.PressureVessel.LaunchAlongsideSteam.Instance",
            )
            .is_some_and(|pid| pid.parse::<u32>().is_ok())
        });
        let instance = instances
            .next()
            .context("Open Steam before importing a game")?;
        ensure!(
            instances.next().is_none(),
            "Multiple Steam runtime instances are active"
        );
        let status = Command::new(launcher)
            .args([instance, "--", "/bin/sh", "-c",
                "set -C; ( : > /tmp/addnonsteamgamefile ) 2>/dev/null || { test -f /tmp/addnonsteamgamefile && test ! -L /tmp/addnonsteamgamefile; }",
            ])
            .status()?;
        ensure!(
            status.success(),
            "Could not prepare the Steam runtime for import"
        );
        return Ok(());
    }

    let marker = env::temp_dir().join("addnonsteamgamefile");
    match fs::File::options()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(_) => Ok(()),
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists
                && fs::symlink_metadata(&marker)?.is_file() =>
        {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("Creating {}", marker.display())),
    }
}

fn executable(name: &str) -> Result<PathBuf> {
    env::split_paths(&env::var_os("PATH").context("PATH is unset")?)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(name))
        .find(|path| {
            fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .with_context(|| format!("Cannot find {name} on PATH"))
}

fn as_utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("Path is not UTF-8: {}", path.display()))
}

fn desktop_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn desktop_arg(value: &str) -> String {
    let mut arg = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' | '"' | '`' | '$' => {
                arg.push('\\');
                arg.push(ch);
            }
            '%' => arg.push_str("%%"),
            _ => arg.push(ch),
        }
    }
    arg.push('"');
    desktop_value(&arg)
}

fn encode_path(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(encoded, "%{byte:02X}").expect("writing to a String");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_steam_shortcut_rungameid() {
        assert_eq!(steam_shortcut_game_id(3589376938), 15416256561760174080);
    }

    #[test]
    fn builds_clean_desktop_slugs() {
        assert_eq!(game_slug("ROBOBEAT", "abc"), "robobeat");
        assert_eq!(game_slug("DEATHLOOP", "abc"), "deathloop");
        assert_eq!(
            game_slug("Alan Wake 2: Deluxe!", "abc"),
            "alan-wake-2-deluxe"
        );
        assert_eq!(game_slug("!!!", "FallbackID"), "fallbackid");
    }
}
