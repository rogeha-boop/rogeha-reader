"""Makes the Store package's tile pictures and the Store logos from the app icon.

    cargo build --release -p rogeha-core --example svg2rgba
    python package/make_assets.py

Needs Pillow. Every picture comes from the one icon, crates/app/assets/rogeha-reader-icon.svg:
the rounded tile with transparent corners, as the studio's other apps (Rogeha Sidenote) do it.

- Partner Center's Store logos (300 and 2160): the tile fills the square, with no plate and no
  margin, so the Store list shows it as large as the studio's other apps.
- The small logo (Start's app list, the taskbar, Settings, the Store app's library): the tile fills
  it, at every scale and target size, also as "unplated" so Windows does not shrink it onto a
  coloured plate.
- The Start tiles: the tile at two thirds of the height, centred on transparent.

The pictures carry Windows' resource qualifiers (scale-100, targetsize-24, altform-unplated), so
Windows picks the sharp one for each place. tools/package.ps1 indexes them into resources.pri.
"""
import os
import subprocess
import tempfile

from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SVG = os.path.join(ROOT, "crates", "app", "assets", "rogeha-reader-icon.svg")
TOOL = os.path.join(ROOT, "target", "release", "examples", "svg2rgba.exe")
ASSETS = os.path.join(ROOT, "package", "Assets")
LOGOS = os.path.join(ROOT, "package", "store-logos")


def icon(size):
    """The tile at `size` dots."""
    with tempfile.TemporaryDirectory() as tmp:
        raw = os.path.join(tmp, "icon.rgba")
        subprocess.run([TOOL, SVG, str(size), raw], check=True)
        return Image.frombytes("RGBA", (size, size), open(raw, "rb").read())


def canvas(width, height, icon_size):
    """The tile centred on a transparent picture."""
    picture = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    mark = icon(icon_size)
    picture.paste(mark, ((width - icon_size) // 2, (height - icon_size) // 2), mark)
    return picture


def save(picture, folder, name):
    os.makedirs(folder, exist_ok=True)
    path = os.path.join(folder, name)
    picture.save(path, optimize=True)
    print(os.path.relpath(path, ROOT), picture.size)


def main():
    for old in os.listdir(ASSETS) if os.path.isdir(ASSETS) else []:
        os.remove(os.path.join(ASSETS, old))
    # The small logo: Start's app list, the taskbar, Settings > Apps. The tile fills it.
    for scale in (100, 125, 150, 200, 400):
        size = round(44 * scale / 100)
        save(canvas(size, size, size), ASSETS, f"Square44x44Logo.scale-{scale}.png")
    for size in (16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256):
        picture = canvas(size, size, size)
        save(picture, ASSETS, f"Square44x44Logo.targetsize-{size}.png")
        save(picture, ASSETS, f"Square44x44Logo.targetsize-{size}_altform-unplated.png")
        save(picture, ASSETS, f"Square44x44Logo.targetsize-{size}_altform-lightunplated.png")
    # Start tiles: the tile at two thirds of the height. The package logo fills its square.
    for scale in (100, 200):
        save(canvas(150 * scale // 100, 150 * scale // 100, 100 * scale // 100), ASSETS, f"Square150x150Logo.scale-{scale}.png")
        save(canvas(310 * scale // 100, 150 * scale // 100, 100 * scale // 100), ASSETS, f"Wide310x150Logo.scale-{scale}.png")
        save(canvas(50 * scale // 100, 50 * scale // 100, 50 * scale // 100), ASSETS, f"StoreLogo.scale-{scale}.png")
    # The file icon for PDFs and e-books that open with the reader.
    for scale in (100, 200):
        size = 44 * scale // 100
        save(canvas(size, size, size), ASSETS, f"Document44x44Logo.scale-{scale}.png")
    # Partner Center's Store logos: the rounded tile, filling the square.
    save(icon(300), LOGOS, "RogehaReader-300.png")
    save(icon(2160), LOGOS, "RogehaReader-2160.png")


if __name__ == "__main__":
    main()
