# Dito app icon export

Source: `design:brand/app-icon` in `design/dito.figcraft`. The app icon has no green dot; the dot appears only beside text (the DITO. wordmark and the sidebar engine dot).

Every SVG is one layer on a 1024 by 1024 canvas with no background, mask, blur, shadow, specular highlight or text. Each layer keeps its own fills from the design file. Icon Composer adds the background fill and the glass effects.

## Layers, back to front

| Icon Composer group | Light | Dark | Fill in the SVG |
| --- | --- | --- | --- |
| `back` | `back.svg` | `back-dark.svg` | Light: dots `#F6DA97`, `#C2A765`, `#AA8C40`; lines are gradients `#E7D095` to `#E0C47D`, `#F8E1A9` to `#F6DA97`, `#D4D1C9` to `#B8B3A9`, `#EBE8E1` to `#DDDAD0`. Dark: dots `#5A564B`, `#7A6A3E`, `#AA8C40`; lines `#6D603C` to `#7A6A3E`, `#4E4A40` to `#545046`, `#5F4D1E` to `#685218`, `#6A665C` to `#625E55` |
| `d` | `d.svg` | `d-dark.svg` | Vertical gradient. Light: `#4E4A40` to `#3B382F`. Dark: `#FFF9EB` to `#EDE5D0` |

The `front` group of the current `assets/icon/Dito.icon` (the green dot, `front.svg`) is removed.

## Set in Icon Composer

- Background fill, a linear gradient from top to bottom. Light: `#FFF9EB` to `#FFECBD`. Dark: `#4B473D` to `#38352F`. These are the values already in `Dito.icon/icon.json`.
- Glass, blur, translucency and shadow settings per group stay as they are in `Dito.icon/icon.json`.

## Flat fallback

`Dito-1024.png`: the light icon at 824 px, centered on a transparent 1024 px canvas, the same inset as `assets/icon/AppIcon-1024.png`. It is a flat render without glass; regenerate a glass version with `scripts/icon.sh preview` if needed.
