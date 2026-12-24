# /// script
# requires-python = ">=3.12"
# dependencies = ["pillow>=12"]
# ///
"""Draws the invented documents in app/tests/documents.

Everything in them is made up, so they can be shared, unlike real scans. The tests lay them on a
drawn scanner glass (app/src/document_tests.rs) and compare the finished page with the drawing.

    uv run shinscan/tools/test-documents.py
"""

import math
import random
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "shinscan/app/tests/documents"
FONTS = ROOT / "third_party/rune/crates/rune/assets"
TEXT = (
    "Thank you for your letter about the garden. The new beds along the wall get sun until late in the afternoon. "
    "We suggest lavender, sage and thyme there, because they need little water once they have settled in. "
    "The path will be laid in reclaimed brick and leads from the kitchen door to the old apple tree. "
    "Work can start in the second week of June and takes about nine days if the weather stays dry. "
)


class Page:
    """A sheet measured in millimetres."""

    def __init__(self, name, w, h, dpi=300, paper=(252, 252, 250)):
        self.name, self.w, self.h, self.dpi = name, w, h, dpi
        self.image = Image.new("RGB", (self.px(w), self.px(h)), paper)
        self.draw = ImageDraw.Draw(self.image)
        self.random = random.Random(name)
        self.mask = None

    def px(self, mm):
        return round(mm / 25.4 * self.dpi)

    def text(self, x, y, words, size=3.6, font="Inter-Regular", ink=(35, 35, 38), anchor="ls"):
        face = ImageFont.truetype(FONTS / f"{font}.ttf", self.px(size))
        self.draw.text((self.px(x), self.px(y)), words, font=face, fill=ink, anchor=anchor)
        return self.draw.textlength(words, font=face) / self.dpi * 25.4

    def paragraph(self, x, y, width, words, size=3.6, pitch=5.2, **kw):
        line = ""
        for word in words.split():
            face = ImageFont.truetype(FONTS / f"{kw.get('font', 'Inter-Regular')}.ttf", self.px(size))
            if self.draw.textlength(f"{line} {word}", font=face) > self.px(width):
                self.text(x, y, line, size, **kw)
                line, y = word, y + pitch
            else:
                line = f"{line} {word}".strip()
        self.text(x, y, line, size, **kw)
        return y + pitch

    def box(self, x0, y0, x1, y1, fill=None, outline=None, line=0.25, radius=0.0):
        at = [self.px(v) for v in (x0, y0, x1, y1)]
        self.draw.rounded_rectangle(at, self.px(radius), fill, outline, self.px(line) if outline else 0)

    def rule(self, x0, y, x1, ink=(60, 60, 60), line=0.3):
        self.box(x0, y, x1, y + line, ink)

    def picture(self, x0, y0, x1, y1):
        """A landscape in full color, so that nothing in it looks like paper."""
        w, h = self.px(x1) - self.px(x0), self.px(y1) - self.px(y0)
        img = Image.new("RGB", (w, h))
        d = ImageDraw.Draw(img)
        for y in range(h):
            t = y / h
            d.line([(0, y), (w, y)], (int(70 + 160 * t), int(120 + 50 * t), int(190 - 90 * t)))
        d.ellipse([w * 0.66, h * 0.16, w * 0.76, h * 0.16 + w * 0.1], (250, 220, 130))
        for i, color in enumerate([(120, 95, 130), (80, 80, 110), (45, 75, 60), (30, 50, 38)]):
            top = [(x, h * (0.45 + 0.14 * i) + h * 0.06 * math.sin(x / w * (5 + 3 * i) + i * 2)) for x in range(0, w + 8, 8)]
            d.polygon([*top, (w + 8, h), (0, h)], color)
        self.image.paste(img, (self.px(x0), self.px(y0)))

    def round(self, radius):
        self.mask = Image.new("L", self.image.size, 0)
        ImageDraw.Draw(self.mask).rounded_rectangle([0, 0, self.image.width - 1, self.image.height - 1], self.px(radius), 255)

    def tear(self, depth, ends=("top", "bottom"), teeth=None):
        """Rough ends, or the even teeth of a printer's cutter `teeth` mm wide."""
        self.mask = Image.new("L", self.image.size, 255)
        d, w, h = ImageDraw.Draw(self.mask), *self.image.size
        for end in ends:
            cut, edge = depth / 2, []
            for x in range(0, w + 1, 4):
                if teeth:
                    at = abs((x / self.dpi * 25.4 / teeth) % 1 * 2 - 1) * depth
                else:
                    cut = min(max(cut + self.random.uniform(-0.12, 0.12), 0.1), depth)
                    at = cut
                edge.append((x, self.px(at) if end == "top" else h - self.px(at)))
            out = 0 if end == "top" else h
            d.polygon([(0, out), *edge, (w, out)], 0)

    def save(self, colors=64):
        img = self.image.quantize(colors, dither=Image.Dither.NONE)
        if self.mask:
            img = self.image.convert("RGB")
            img.putalpha(self.mask)
        img.save(OUT / f"{self.name}.png", optimize=True, dpi=(self.dpi, self.dpi))


def letter():
    p = Page("letter", 210, 297, 200)
    p.box(20, 20, 30, 30, (20, 110, 90), radius=1.5)
    p.text(34, 26, "Example Garden Studio", 6, "Inter-SemiBold", (20, 110, 90))
    p.text(34, 31, "12 Sample Street, Exampleton", 3)
    p.text(20, 55, "4 May 2026")
    p.text(20, 68, "Your garden plan", 5, "Inter-SemiBold")
    y = 78
    for _ in range(3):
        y = p.paragraph(20, y, 170, TEXT) + 3
    for name, price in (("Terrace, 14 square metres", "1,240.00"), ("Path in brick", "860.00"), ("Total", "2,100.00")):
        p.rule(20, y - 1, 190)
        p.text(20, y + 5, name)
        p.text(190, y + 5, price, anchor="rs")
        y += 8
    p.text(20, y + 14, "Sam Example", 6, "Inter-Medium", (25, 45, 140))
    p.save()


def contract():
    p = Page("contract", 210, 297, 200)
    p.text(105, 28, "Agreement on the use of a garden shed", 5, "Inter-SemiBold", anchor="ms")
    y = 42
    for i in range(1, 9):
        p.text(20, y, f"{i}.", font="Inter-SemiBold")
        y = p.paragraph(28, y, 162, TEXT[: 260 + 40 * (i % 4)], 3.4, 4.8) + 3
    p.rule(20, 275, 85)
    p.rule(125, 275, 190)
    p.save(16)


def faded():
    p = Page("faded-copy", 210, 297, 200, (247, 247, 247))
    y = 30
    for _ in range(7):
        y = p.paragraph(22, y, 165, TEXT, ink=(196, 196, 196)) + 4
    p.save(16)


def notes():
    """Pencil on squared paper: joined strokes, with no letters in them."""
    p = Page("notes", 148, 210, 200, (250, 249, 243))
    for i in range(1, 42):
        p.box(0, i * 5, 148, i * 5 + 0.12, (214, 224, 236))
        if i < 30:
            p.box(i * 5, 0, i * 5 + 0.12, 210, (214, 224, 236))
    for row in range(14):
        x, y = 14, 22 + row * 12
        while x < 128 - p.random.uniform(0, 35):
            word = []
            for step in range(p.random.randint(14, 40)):
                word.append((p.px(x), p.px(y - 1.4 * math.sin(step * 0.9) - p.random.choice([0, 0, 0, 2.2]))))
                x += 0.55
            p.draw.line(word, (88, 88, 92), p.px(0.45), "curve")
            x += 4
    p.save(24)


def invoice():
    p = Page("invoice", 140, 210, 200)
    p.text(12, 18, "INVOICE", 7, "Inter-SemiBold", (170, 40, 40))
    p.text(128, 18, "No. 00042", 4, anchor="rs")
    p.text(12, 30, "Sample Bicycle Repair, 3 Example Road")
    p.box(12, 40, 128, 170, outline=(90, 90, 90))
    for x in (28, 100):
        p.box(x, 40, x + 0.25, 170, (90, 90, 90))
    for i, (n, what, cost) in enumerate((("2", "Inner tube", "11.80"), ("1", "Brake cable", "6.50"), ("1", "Labour, one hour", "38.00"))):
        y = 54 + i * 10
        p.text(16, y, n)
        p.text(32, y, what)
        p.text(125, y, cost, anchor="rs")
        p.rule(12, y + 4, 128, (150, 150, 150))
    p.text(100, 182, "Total", 4.4, "Inter-SemiBold", anchor="rs")
    p.text(125, 182, "56.30", 4.4, "Inter-SemiBold", anchor="rs")
    p.text(12, 198, "Please pay within fourteen days. Thank you.")
    p.save(32)


def shop_receipt(name, w, h, tear):
    p = Page(name, w, h, paper=(249, 249, 251))
    mono, mid = {"font": "IBMPlexMono-Regular", "ink": (45, 45, 52)}, w / 2
    p.text(mid, 14, "SAMPLE MARKET", 4.6, anchor="ms", **mono)
    p.text(mid, 19, "1 EXAMPLE SQUARE", 2.8, anchor="ms", **mono)
    p.text(mid, 24, "05/05/2026 17:42", 2.8, anchor="ms", **mono)
    y, items = 32, ("SOURDOUGH BREAD", "APPLES 1.2 KG", "OLIVE OIL 0.5 L", "COFFEE BEANS", "OAT MILK", "BASIL", "RICE 1 KG", "TOMATOES")
    total, i = 0, 0
    while y < h - 48:
        cost = 120 + p.random.randint(0, 700)
        total += cost
        p.text(5, y, items[i % len(items)], 2.8, **mono)
        p.text(w - 5, y, f"{cost / 100:.2f}", 2.8, anchor="rs", **mono)
        y, i = y + 4.6, i + 1
    p.rule(5, y - 2, w - 5)
    p.text(5, y + 4, "TOTAL", 4.2, **mono)
    p.text(w - 5, y + 4, f"{total / 100:.2f}", 4.2, anchor="rs", **mono)
    p.text(mid, y + 13, "PAID BY CARD", 2.8, anchor="ms", **mono)
    x = 14
    while x < w - 14:
        bar = p.random.choice((0.25, 0.5, 0.75))
        p.box(x, y + 17, x + bar, y + 27, (45, 45, 52))
        x += bar + p.random.choice((0.3, 0.55))
    p.text(mid, y + 33, "THANK YOU FOR YOUR VISIT", 2.8, anchor="ms", **mono)
    tear(p)
    p.save(16)


def card_front():
    p = Page("card-front", 85.6, 53.98, paper=(205, 219, 233))
    for i in range(0, 90, 2):
        p.draw.arc([p.px(i - 40), p.px(-30), p.px(i + 40), p.px(80)], 0, 360, (190, 207, 226), 1)
    p.box(0, 0, 85.6, 9, (52, 84, 140))
    p.text(5, 6.4, "IDENTITY CARD", 4, "Inter-SemiBold", (240, 244, 250))
    p.text(81, 6.4, "SPECIMEN", 3, "Inter-Medium", (240, 244, 250), "rs")
    p.picture(5, 14, 28, 44)
    for i, (label, value) in enumerate((("Surname", "EXAMPLE"), ("Given names", "SAM ALEX"), ("Date of birth", "01.02.1990"), ("Valid until", "03.04.2031"))):
        p.text(33, 16 + i * 8.4, label, 2, ink=(70, 85, 110))
        p.text(33, 20 + i * 8.4, value, 3.2, "Inter-Medium", (30, 34, 44))
    p.text(5, 50, "X0000000", 3, "IBMPlexMono-Regular")
    p.round(3.18)
    p.save()


def card_back():
    p = Page("card-back", 85.6, 53.98, paper=(222, 214, 200))
    p.box(0, 5, 85.6, 17.7, (28, 26, 26))
    p.box(5, 22, 60, 30, (246, 246, 242))
    p.text(63, 27.5, "000", 3.4, "IBMPlexMono-Regular")
    p.paragraph(5, 37, 74, "This specimen card belongs to nobody. If found, please return it to 12 Sample Street, Exampleton.", 2.2, 3.2)
    p.text(5, 50, "SAMPLE BANK", 3.2, "Inter-SemiBold", (120, 50, 40))
    p.round(3.18)
    p.save()


def business(name, w, h):
    p = Page(name, w, h, paper=(251, 251, 249))
    p.box(7, 8, 15, 16, (200, 90, 40), radius=4)
    p.text(19, 13.6, "Sample Bicycle Repair", 4, "Inter-SemiBold")
    p.text(7, 30, "Alex Example", 4.4, "Inter-Medium")
    p.text(7, 35, "Workshop manager", 2.8)
    p.text(7, 43, "3 Example Road, Exampleton", 2.6)
    p.text(7, 47, "alex@bicycles.example", 2.6)
    p.save()


def machine_line(p, x, y, words, width):
    size = width / len(words) / 0.6
    p.text(x, y, words, size, "IBMPlexMono-Regular", (30, 30, 34))


def data_page(p, y0):
    p.text(7, y0 + 10, "PASSPORT", 4.4, "Inter-SemiBold", (90, 40, 50))
    p.text(118, y0 + 10, "SPECIMEN", 3.4, "Inter-Medium", (90, 40, 50), "rs")
    p.picture(7, y0 + 16, 40, y0 + 58)
    for i, (label, value) in enumerate((("Surname", "EXAMPLE"), ("Given names", "SAM ALEX"), ("Date of birth", "01 FEB 1990"), ("Date of expiry", "03 APR 2031"), ("Passport number", "X0000000"))):
        p.text(46, y0 + 19 + i * 9.4, label, 2.2, ink=(110, 90, 95))
        p.text(46, y0 + 23.4 + i * 9.4, value, 3.6, "Inter-Medium")
    machine_line(p, 6, y0 + 74, "P<XXXEXAMPLE<<SAM<ALEX<<<<<<<<<<<<<<<<<<<<<<", 113)
    machine_line(p, 6, y0 + 81, "X0000000<0XXX9002011X3104030<<<<<<<<<<<<<<00", 113)


def passports():
    p = Page("passport-open", 125, 176, paper=(224, 216, 212))
    for i in range(-20, 200, 4):
        p.draw.arc([p.px(i - 60), p.px(-20), p.px(i + 60), p.px(196)], 0, 360, (212, 203, 202), 1)
    y = p.paragraph(12, 22, 100, "The bearer of this specimen does not exist. It is not valid for travel to any place, real or invented.", 3.2, 5)
    p.text(12, y + 8, "Signature of the bearer", 2.4, ink=(110, 90, 95))
    data_page(p, 88)
    # The fold: a soft shadow that is darkest in the middle.
    for i in range(p.px(4)):
        dark = 1 - 0.32 * math.sin(math.pi * i / p.px(4))
        y = p.px(86) + i
        row = p.image.crop((0, y, p.image.width, y + 1)).point(lambda v, dark=dark: int(v * dark))
        p.image.paste(row, (0, y))
    p.save()

    p = Page("passport-closed", 88, 125, paper=(96, 30, 42))
    for _ in range(9000):
        x, y = p.random.randrange(p.image.width), p.random.randrange(p.image.height)
        p.draw.line([(x, y), (x + p.random.randint(-6, 6), y + p.random.randint(-6, 6))], p.random.choice(((88, 26, 38), (106, 36, 48))))
    gold = (196, 164, 96)
    p.text(44, 24, "UNION OF EXAMPLES", 4.6, "Inter-Medium", gold, "ms")
    p.draw.ellipse([p.px(26), p.px(40), p.px(62), p.px(76)], outline=gold, width=p.px(0.8))
    p.text(44, 62, "EX", 12, "Inter-SemiBold", gold, "ms")
    p.text(44, 100, "PASSPORT", 6.4, "Inter-SemiBold", gold, "ms")
    p.save()


def photos():
    p = Page("photo", 150, 100, 200)
    p.picture(0, 0, 150, 100)
    p.save(128)


def magazine():
    p = Page("magazine", 210, 280, 300, (246, 245, 240))
    p.picture(0, 0, 210, 120)
    # Printed dots, 0.3 mm apart.
    pixels, step = p.image.load(), 5 / 1.6
    for y in range(p.px(120)):
        for x in range(p.image.width):
            dot = math.cos(2 * math.pi * (x + y) / 2 / step * 1.41) * math.cos(2 * math.pi * (x - y) / 2 / step * 1.41)
            pixels[x, y] = tuple(max(0, min(255, int(v + 46 * dot))) for v in pixels[x, y])
    p.text(16, 142, "The quiet garden", 12, "Inter-SemiBold")
    for x in (16, 112):
        p.paragraph(x, 156, 84, TEXT * 2, 3.3, 5)
    p.save()


def letter_with_pictures():
    p = Page("letter-with-pictures", 210, 297, 200)
    p.text(20, 26, "Two views from the terrace", 5.4, "Inter-SemiBold")
    p.picture(20, 34, 105, 90)
    p.paragraph(112, 40, 78, TEXT)
    p.picture(120, 150, 190, 245)
    p.paragraph(20, 156, 92, TEXT)
    p.save()


def nearly_blank():
    p = Page("nearly-blank", 210, 297, 200)
    p.text(105, 285, "This page was left blank on purpose.", 3, anchor="ms")
    p.save(8)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    letter(), contract(), faded(), notes(), invoice()
    shop_receipt("receipt-80", 80, 170, lambda p: p.tear(1.0, teeth=1.6))
    shop_receipt("receipt-58", 58, 118, lambda p: p.tear(1.0, teeth=1.6))
    shop_receipt("receipt-torn", 58, 130, lambda p: p.tear(5.0))
    card_front(), card_back()
    business("business-card", 85, 55), business("business-card-us", 88.9, 50.8)
    passports(), photos(), magazine(), letter_with_pictures(), nearly_blank()
