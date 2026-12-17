"""Erzeugt icons/icon.ico und icons/icon.png (App-Symbol: zwei Schieberegler auf Nachtblau)."""
import sys
from pathlib import Path
from PIL import Image, ImageDraw

out = Path(sys.argv[1] if len(sys.argv) > 1 else "icons")
S = 1024
W = (255, 255, 255, 255)
BG = (31, 52, 92, 255)
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(img)
d.rounded_rectangle((40, 40, S - 40, S - 40), radius=230, fill=BG)
for y, x in ((360, 660), (664, 364)):
    d.rounded_rectangle((200, y - 34, 824, y + 34), radius=34, fill=W)
    d.ellipse((x - 128, y - 128, x + 128, y + 128), fill=W)
    d.ellipse((x - 62, y - 62, x + 62, y + 62), fill=BG)
img.resize((512, 512), Image.LANCZOS).save(out / "icon.png")
sizes = [(s, s) for s in (16, 20, 24, 32, 40, 48, 64, 128, 256)]
img.resize((256, 256), Image.LANCZOS).save(out / "icon.ico", sizes=sizes)
print("ok")
