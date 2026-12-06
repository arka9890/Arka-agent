#!/usr/bin/env python3
"""Buat ikon Arka Agent: icon.ico (multi-size) + icon.png (512).

Murni Pillow, tanpa dependensi eksternal. Dipakai sekali saat pengembangan;
hasilnya di-commit ke repo supaya build Windows tidak perlu Pillow.
"""
from PIL import Image, ImageDraw, ImageFont
import os

SIZE = 512
OUT_ICO = os.path.join(os.path.dirname(__file__), "icon.ico")
OUT_PNG = os.path.join(os.path.dirname(__file__), "icon.png")


def rounded(im, radius):
    mask = Image.new("L", im.size, 0)
    d = ImageDraw.Draw(mask)
    d.rounded_rectangle([0, 0, im.size[0] - 1, im.size[1] - 1], radius=radius, fill=255)
    im.putalpha(mask)
    return im


def main():
    im = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)

    # Latar: kotak membulat gradien biru tua -> biru muda.
    top = (24, 58, 128)
    bot = (62, 148, 255)
    for y in range(SIZE):
        t = y / (SIZE - 1)
        c = tuple(int(top[i] + (bot[i] - top[i]) * t) for i in range(3))
        d.line([(0, y), (SIZE, y)], fill=c + (255,))

    im = rounded(im, radius=int(SIZE * 0.22))

    # Aksen bawah: garis putih transparan (mengesankan "fondasi").
    d = ImageDraw.Draw(im)
    accent_y = int(SIZE * 0.72)
    d.rounded_rectangle(
        [int(SIZE*0.16), accent_y, int(SIZE*0.84), int(SIZE*0.80)],
        radius=int(SIZE*0.03), fill=(255, 255, 255, 200),
    )

    # Huruf "A" — stroke tebal, putih.
    try:
        font = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                                  int(SIZE * 0.52))
    except Exception:
        font = ImageFont.load_default()
    bbox = d.textbbox((0, 0), "A", font=font)
    w = bbox[2] - bbox[0]
    h = bbox[3] - bbox[1]
    x = (SIZE - w) / 2 - bbox[0]
    y = (SIZE - h) / 2 - bbox[1] - int(SIZE * 0.03)
    d.text((x, y), "A", font=font, fill=(255, 255, 255, 255),
           stroke_width=int(SIZE * 0.02), stroke_fill=(255, 255, 255, 255))

    im.save(OUT_PNG)

    # ICO multi-size: 16, 24, 32, 48, 64, 128, 256.
    sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    im.save(OUT_ICO, sizes=sizes)

    print("tulis", OUT_PNG, im.size)
    print("tulis", OUT_ICO, sizes)


if __name__ == "__main__":
    main()
