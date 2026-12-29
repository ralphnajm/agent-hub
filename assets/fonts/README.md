# Static emphasis faces

These are full-coverage instances of the system fonts, not a new default theme
font. The regular faces still come from the system. See **Static font weights**
in [THIRD-PARTY-NOTICES.md](../../THIRD-PARTY-NOTICES.md) for the SIL OFL 1.1 terms.

The input files are from Fedora's `adwaita-sans-fonts-51.0-1.fc45` and
`google-noto-sans-mono-vf-fonts-20260601-3.fc45` packages:

| Input | SHA-256 |
| --- | --- |
| `AdwaitaSans-Regular.ttf` | `8381c33b9a44f066f2b99dba3d416a2342891e28c956a35dfd8d16ee2987e6d4` |
| `AdwaitaSans-Italic.ttf` | `a3dc55af75f746756596dca37f3ff7c0f0b015f2fd2e87f2cf0ef4a69d4f3015` |
| `NotoSansMono[wght].ttf` (2.014) | `3c874b97ce11dc54de004c81df02c8f0974033ed1b113377130cbdd71d478f11` |

From this directory, with those three input files in `$SOURCE`, run:

```bash
for style in Regular Italic; do
    suffix=${style#Regular}
    for spec in 500:Medium 600:Semibold 700:Bold; do
        uvx --from fonttools==4.61.1 fonttools varLib.instancer \
            "$SOURCE/AdwaitaSans-$style.ttf" opsz=14 wght="${spec%:*}" \
            --update-name-table -o "AdwaitaSans-${spec#*:}$suffix.ttf"
    done
done
uvx --from fonttools==4.61.1 fonttools varLib.instancer \
    "$SOURCE/NotoSansMono[wght].ttf" wght=700 \
    --update-name-table -o NotoSansMono-Bold.ttf
```

`opsz=14` is Adwaita Sans's default optical size. The instances keep their
original family names so GPUI can match them alongside the system's regular
face. No font files are installed on the system.
