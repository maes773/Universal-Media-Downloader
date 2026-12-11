#!/usr/bin/env python3
"""Genera el logo de UMD (assets/logo.png e assets/icon.ico). Requiere Pillow.

Diseño propio: cuadrado redondeado azul con relieve suave, flecha de descarga
y bandeja. Se ejecuta a mano solo si se quiere modificar el logo.
"""
from pathlib import Path
from PIL import Image, ImageChops, ImageDraw, ImageFilter

OUT = Path(__file__).resolve().parent.parent / "crates" / "umd-app" / "assets"
S = 1024  # lienzo de trabajo; se reduce al exportar


def rounded(size, box, radius, fill):
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    ImageDraw.Draw(layer).rounded_rectangle(box, radius=radius, fill=fill)
    return layer


def gradient(size, top, bottom):
    g = Image.new("RGBA", (size, size))
    px = g.load()
    for y in range(size):
        t = y / (size - 1)
        c = tuple(int(top[i] + (bottom[i] - top[i]) * t) for i in range(3)) + (255,)
        for x in range(size):
            px[x, y] = c
    return g


def build():
    canvas = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    box = (96, 96, S - 96, S - 96)
    radius = 230

    # Sombra suave inferior-derecha (relieve neumórfico)
    shadow = rounded(S, tuple(v + 18 for v in box), radius, (20, 40, 110, 120)).filter(ImageFilter.GaussianBlur(26))
    canvas.alpha_composite(shadow)

    # Cuerpo con degradado azul recortado al cuadrado redondeado
    mask = rounded(S, box, radius, (255, 255, 255, 255)).getchannel("A")
    body = gradient(S, (104, 142, 255), (52, 92, 224))
    body.putalpha(mask)
    canvas.alpha_composite(body)

    # Brillo superior-izquierdo
    glow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    ImageDraw.Draw(glow).ellipse((60, 20, 720, 560), fill=(255, 255, 255, 70))
    glow = glow.filter(ImageFilter.GaussianBlur(60))
    glow.putalpha(ImageChops.multiply(glow.getchannel("A"), mask))
    canvas.alpha_composite(glow)

    # Flecha de descarga y bandeja (blancas)
    white = (255, 255, 255, 255)
    d = ImageDraw.Draw(canvas)
    cx = S // 2
    d.rounded_rectangle((cx - 48, 262, cx + 48, 560), radius=40, fill=white)       # asta
    d.polygon([(cx - 190, 500), (cx + 190, 500), (cx, 700)], fill=white)            # punta
    d.rounded_rectangle((cx - 270, 742, cx + 270, 810), radius=34, fill=white)      # bandeja
    d.rounded_rectangle((cx - 270, 690, cx - 202, 810), radius=34, fill=white)      # borde izq.
    d.rounded_rectangle((cx + 202, 690, cx + 270, 810), radius=34, fill=white)      # borde der.
    return canvas


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    img = build()
    img.resize((256, 256), Image.LANCZOS).save(OUT / "logo.png")
    img.save(OUT / "icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
    print("generado:", OUT / "logo.png", OUT / "icon.ico")


main()
