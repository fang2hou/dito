# Dito updater icon export

Source: `design:brand/updater-icon` in `design/dito.figcraft`. The Dito app icon composition with a green badge carrying an upward arrow, for the updater helper app.

Every SVG is one layer on a 1024 by 1024 canvas with no background, mask, blur, shadow, specular highlight or text (the arrow is an outlined fill, not a stroke). Each layer keeps its own fills from the design file. Icon Composer adds the background fill and the glass effects.

## Layers, back to front

| Icon Composer group | Light | Dark | Fill in the SVG |
| --- | --- | --- | --- |
| `back` | `back.svg` | `back-dark.svg` | Same as the Dito app icon. Light: dots `#F6DA97`, `#C2A765`, `#AA8C40`; lines are gradients `#E7D095` to `#E0C47D`, `#F8E1A9` to `#F6DA97`, `#D4D1C9` to `#B8B3A9`, `#EBE8E1` to `#DDDAD0`. Dark: dots `#5A564B`, `#7A6A3E`, `#AA8C40`; lines `#6D603C` to `#7A6A3E`, `#4E4A40` to `#545046`, `#5F4D1E` to `#685218`, `#6A665C` to `#625E55` |
| `d` | `d.svg` | `d-dark.svg` | Vertical gradient. Light: `#4E4A40` to `#3B382F`. Dark: `#FFF9EB` to `#EDE5D0` |
| `badge`, layer `disc` | `badge.svg` | `badge-dark.svg` | Diameter 360, centered at 756, 756. Gradient `#34B494` to `#22997B`, top left to bottom right, the same in both appearances |
| `badge`, layer `arrow` | `arrow.svg` | `arrow-dark.svg` | 240 by 230 at 636, 641. Solid `#FFFFFF`, the same in both appearances |

The badge and arrow keep their colors in Dark, so the dark files equal the light ones. They are kept as separate files so every layer has a light and a dark version. Put the disc and the arrow in one front group so they move together, or in two groups if the arrow needs its own glass depth.

## Set in Icon Composer

- Background fill, a linear gradient from top to bottom. Light: `#FFF9EB` to `#FFECBD`. Dark: `#4B473D` to `#38352F`. These are the same as `assets/icon/Dito.icon/icon.json`.
- Copy the `back` and `d` group settings from `Dito.icon/icon.json`. For `badge`, start from the old `front` group settings of `Dito.icon` (blur material 0.5, refractivity 0.5 strength and depth, neutral shadow 0.3).
- The Clear and Tinted renditions in the design file are hand approximations. Confirm them with `scripts/icon.sh preview` once the document compiles.

## Flat fallback

`DitoUpdater-1024.png`: the light icon at 824 px, centered on a transparent 1024 px canvas, the same inset as `assets/icon/AppIcon-1024.png`. It is a flat render without glass.
