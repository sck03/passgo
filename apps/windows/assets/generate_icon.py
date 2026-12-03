"""Deterministic raster export of the project's vector mark; Pillow is build tooling only."""
from pathlib import Path
from PIL import Image, ImageDraw

root = Path(__file__).parent
scale = 4
image = Image.new("RGBA", (256 * scale, 256 * scale))
draw = ImageDraw.Draw(image)
def points(values):
    return [(x * scale, y * scale) for x, y in values]
def line(values, color, width):
    pts = points(values)
    draw.line(pts, fill=color, width=width * scale, joint="curve")
    r = width * scale / 2
    for x, y in [pts[0], pts[-1]]:
        draw.ellipse((x-r, y-r, x+r, y+r), fill=color)
draw.rounded_rectangle((8*scale, 8*scale, 248*scale, 248*scale), 58*scale, fill="#152844")
line([(76,188),(76,68),(136,68)], "white", 23)
draw.arc((80*scale,68*scale,192*scale,164*scale), 270, 90, fill="white", width=23*scale)
line([(136,164),(107,164)], "white", 23)
line([(111,115),(193,115)], "#52dec7", 17)
line([(170,92),(193,115),(170,138)], "#52dec7", 17)
draw.ellipse((64*scale,176*scale,88*scale,200*scale), fill="#52dec7")
image = image.resize((256,256), Image.Resampling.LANCZOS)
image.save(root / "passgo.png")
image.save(root / "passgo.ico", sizes=[(16,16),(20,20),(24,24),(32,32),(40,40),(48,48),(64,64),(128,128),(256,256)])
