# linux-reshade

ReShade effects in Linux games: sharpening, color, ambient occlusion, lighting, depth of field, the `.fx` files you already use, with a panel
to tune everything **while the game runs**. It works in native Vulkan games and in Windows games through Proton.

*Português: [README.md](README.md)*

![The panel with a game open](docs/imagens/painel-en.png)

> **Test version.** It works and the author uses it daily, but on a single machine (Fedora with NVIDIA). If something breaks on yours,
> [tell us](#something-went-wrong): that is why it is here. This is not an official ReShade project and is not affiliated with it.

## Download

The files are on the [**Releases**](https://github.com/lotexiu/linux-reshade/releases) page.

| File | For |
|---|---|
| `linux-reshade-…-x86_64.AppImage` | **any distro.** Make it executable and double-click it |
| `linux-reshade_…_amd64.deb` | Ubuntu 24.04+, Debian 13+, Mint 22+: `sudo apt install ./linux-reshade_*.deb` |
| `linux-reshade-….x86_64.rpm` | Fedora: `sudo dnf install ./linux-reshade-*.rpm` |
| `linux-reshade-…-x86_64.tar.gz` | nothing to install: extract it and run `bin/lrpanel` |
| `linux-reshade-…-flatpak-layer-….flatpak` | only to install the part for Flatpak **games** by hand. The panel does it for you |

You need x86_64 Linux with glibc 2.39 or newer (distros from 2024 on) and a GPU with Vulkan.
Check the file with `sha256sum -c SHA256SUMS --ignore-missing`.

## Use

1. **Open the panel.** The first time, it sets everything up by itself, without asking for a password, and downloads the effects from the
   [official ReShade repository](https://github.com/crosire/reshade-shaders).
2. **On Steam**, put `LINUX_RESHADE=1 %command%` in the game's launch options (a button in the panel copies it).
3. **Start the game**, pick it in the panel and click **Add effect**. Changes apply right away.

`Ctrl+Shift+F10` turns the effects on and off (you can change it in the settings). For a Flatpak game, such as Roblox through Sober, use
**Game ▸ Add Flatpak game…** instead of step 2.

Any other pack of `.fx` effects works: copy it to `~/.local/share/linux-reshade` (`.fx` and `.fxh` in `Shaders`, images in `Textures`) or point
the settings at the folder you already have. ReShade `.ini` presets work as they are.

## What it does

- Several effects in a chain, presets per game, macros, shortcuts per effect and per preset.
- **Depth** (for occlusion, depth of field, lighting): picked automatically in each game, with a manual choice if you need it.
- The cost of each effect in milliseconds, an FPS counter, screenshots with and without effects.
- Interface in English and Portuguese, and everything from the command line too (`lrctl`).
- Nothing in the game's folder and no injected DLL: it is a Vulkan layer, the official way on Linux.

**Not yet:** native OpenGL, 32-bit games, add-ons, effects that read the mouse and keyboard.

## Tested with

Haste (native), Slime Rancher 2, ATLYSS, A Hat in Time and Rocket League (Proton), and Roblox through Sober (Flatpak). Effects and depth are
right in all of them, at 1080p on an RTX 3060. AMD and Intel have not been tested in a real game yet.

## Beware of anti-cheat

No anti-cheat has approved this program, and **an online game may ban players who load a layer**. When in doubt, use it offline only.

## Something went wrong?

Run this and attach the file to an [issue](https://github.com/lotexiu/linux-reshade/issues/new/choose), with the game and what happened:

```sh
lrctl doctor export report.txt --yes
./linux-reshade-*.AppImage --lrctl doctor export report.txt --yes    # with the AppImage
```

The report does not include your user name or your files. Without `--yes` it only shows what would be saved.

The rest of the documentation is in Portuguese: [`docs/`](docs/README.md).
