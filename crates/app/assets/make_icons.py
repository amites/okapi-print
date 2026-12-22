#!/usr/bin/env python3
"""Draws the app's icon and writes every image the app and its bundle use.

The icon is this project's own drawing: a shield cut by four tapering
stripes. Run it from anywhere after changing the shapes below:

    python3 crates/app/assets/make_icons.py

It needs the Pillow package. It writes, beside itself:

    icon.svg            the drawing, for anything that wants a vector
    icon-1024.png       app icon: the shield on a white rounded square
    icon-64.png         the same, for window and tray icons off macOS
    tray-template.png   the bare shield, black on clear, for the macOS menu bar
"""

from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent

# Everything is drawn on a 100 by 100 grid.
GRID = 100

# The shield's outline as path segments: a start point, then quadratic
# curves (control point, end point) and straight lines (end point).
SHIELD_START = (14, 12)
SHIELD = [
    ("curve", (50, 3), (86, 12)),
    ("line", (86, 46)),
    ("curve", (86, 79), (50, 97)),
    ("curve", (14, 79), (14, 46)),
]

# The stripes cut out of the shield. Each is a wedge: two points on its
# wide end, outside the shield, and the tip it tapers to inside.
STRIPES = [
    ((0, 24), (0, 37), (70, 20)),
    ((100, 33), (100, 46), (30, 46)),
    ((0, 54), (0, 67), (70, 50)),
    ((100, 63), (100, 76), (36, 77)),
]

INK = (0, 0, 0, 255)
PAPER = (255, 255, 255, 255)
CLEAR = (0, 0, 0, 0)
# How much of the app icon's square the white tile and the shield fill.
TILE_MARGIN = 0.09
TILE_RADIUS = 0.19
SHIELD_MARGIN = 0.22
TRAY_MARGIN = 0.07
# Shapes are drawn this many times larger and scaled down, for smooth edges.
OVERSAMPLE = 4
CURVE_STEPS = 48


def shield_points():
    """The outline as a list of points, with the curves walked in steps."""
    points = [SHIELD_START]
    for segment in SHIELD:
        start = points[-1]
        if segment[0] == "line":
            points.append(segment[1])
            continue
        control, end = segment[1], segment[2]
        for step in range(1, CURVE_STEPS + 1):
            t = step / CURVE_STEPS
            points.append(
                tuple(
                    (1 - t) ** 2 * start[axis] + 2 * (1 - t) * t * control[axis] + t**2 * end[axis]
                    for axis in (0, 1)
                )
            )
    return points


def shield_image(size, margin):
    """The striped shield in ink on a clear square of `size` pixels."""
    big = size * OVERSAMPLE
    inner = big * (1 - 2 * margin)
    offset = big * margin

    def place(point):
        return (offset + point[0] / GRID * inner, offset + point[1] / GRID * inner)

    mask = Image.new("L", (big, big), 0)
    draw = ImageDraw.Draw(mask)
    draw.polygon([place(point) for point in shield_points()], fill=255)
    for stripe in STRIPES:
        draw.polygon([place(point) for point in stripe], fill=0)
    image = Image.new("RGBA", (big, big), CLEAR)
    image.paste(Image.new("RGBA", (big, big), INK), (0, 0), mask)
    return image.resize((size, size), Image.LANCZOS)


def app_icon(size):
    """The shield on a white rounded tile."""
    big = size * OVERSAMPLE
    tile = Image.new("RGBA", (big, big), CLEAR)
    edge = round(big * TILE_MARGIN)
    ImageDraw.Draw(tile).rounded_rectangle(
        (edge, edge, big - edge, big - edge), radius=round(big * TILE_RADIUS), fill=PAPER
    )
    tile = tile.resize((size, size), Image.LANCZOS)
    tile.alpha_composite(shield_image(size, SHIELD_MARGIN))
    return tile


def svg():
    """The same drawing as a vector: the shield with the stripes cut out."""
    outline = f"M{SHIELD_START[0]} {SHIELD_START[1]}"
    for segment in SHIELD:
        if segment[0] == "line":
            outline += f" L{segment[1][0]} {segment[1][1]}"
        else:
            outline += f" Q{segment[1][0]} {segment[1][1]} {segment[2][0]} {segment[2][1]}"
    outline += " Z"
    cuts = "\n".join(
        "      <polygon points=\"{}\" fill=\"black\"/>".format(" ".join(f"{x},{y}" for x, y in stripe))
        for stripe in STRIPES
    )
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {GRID} {GRID}">
  <title>label-print-bridge</title>
  <defs>
    <mask id="stripes">
      <rect width="{GRID}" height="{GRID}" fill="white"/>
{cuts}
    </mask>
  </defs>
  <path d="{outline}" mask="url(#stripes)"/>
</svg>
"""


def main():
    (HERE / "icon.svg").write_text(svg())
    app_icon(1024).save(HERE / "icon-1024.png")
    app_icon(64).save(HERE / "icon-64.png")
    shield_image(44, TRAY_MARGIN).save(HERE / "tray-template.png")


if __name__ == "__main__":
    main()
