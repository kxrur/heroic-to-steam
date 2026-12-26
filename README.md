# Heroic to Steam

Add Epic games installed through Heroic to the Steam library as non-Steam games, set up their Steam library artwork, and create a visible desktop application shortcut.

## What it does
- Imports installed Epic (`legendary`) games into Steam via `steam://addnonsteamgame/...` without needing to close Steam.
- Launches games through Heroic (`--no-gui --no-sandbox heroic://launch?...`), preserving Heroic's Wine/Proton setup.
- Extracts a 256×256 PNG icon from the game's Windows `.exe` (with fallbacks to Steam's community icon or Heroic's cached image) and installs it to `~/.local/share/icons/hicolor/256x256/apps/<slug>.png` and Steam's `grid/<appid>_icon.png`.
- Fetches official Steam Store artwork (portrait cover `<appid>p`, wide capsule `<appid>`, library hero/wallpaper `<appid>_hero`, and transparent logo `<appid>_logo`) with Heroic/Epic CDN fallbacks, or lets you override any slot with local files or URLs.
- Creates a visible `~/.local/share/applications/<slug>.desktop` entry that launches the game through Steam (`steam://rungameid/<64-bit-id>`).

This version supports native Steam and Heroic on Linux with one local Steam profile.
Keep Steam open and signed in when adding a new game. Both `steam` and `heroic` should be on your `PATH`.

## Install

From the repository root, install with Rust 1.89 or later:

```sh
cargo install --locked --path . --root "$HOME/.local"
```

## Usage

```sh
# List installed Epic games from Heroic
heroic-to-steam list

# Add a game to Steam, fetch artwork, and create a desktop shortcut
heroic-to-steam add "DEATHLOOP"

# Re-apply or update artwork & desktop shortcut for an already-added game
heroic-to-steam customize "DEATHLOOP" --force

# Override specific artwork slots with local files or URLs
heroic-to-steam customize "DEATHLOOP" \
  --steam-appid 1252330 \
  --hero /path/to/wallpaper.jpg \
  --cover /path/to/cover.jpg \
  --wide /path/to/capsule.jpg \
  --logo /path/to/logo.png \
  --icon /path/to/icon.png
```

Useful flags for `add` and `customize`:
- `--steam-appid <id>` — specify the Steam Store AppID if auto-matching misses
- `--cover`, `--wide`, `--hero` (or `--wallpaper`), `--logo`, `--icon` — override individual assets from a local file or HTTP(S) URL
- `--no-fetch` — skip Steam Store network lookup
- `--no-desktop` — skip creating `~/.local/share/applications/<slug>.desktop`
- `--force` — overwrite existing artwork, icon, and desktop shortcut files
