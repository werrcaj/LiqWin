"""Draws the app icon: a glass ball showing the folded colours behind it upside down.
python assets/make_icon.py  ->  app.png (256) + app.ico (16..256; bigger ball up to 32)"""
import os

import cv2
import numpy as np
from PIL import Image

N = 2048
Y, X = ((np.mgrid[0:N, 0:N] + 0.5) / N).astype(np.float32)


def clip(v):
    return np.clip(v, 0, 1)


def rgb(h):
    return np.array([int(h[i : i + 2], 16) / 255 for i in (0, 2, 4)], np.float32)


def over(img, c, a):
    return img * (1 - a[..., None]) + np.asarray(c, np.float32) * a[..., None]


def add(img, c, a):
    """Light on top (screen), never washed out to grey."""
    return 1 - (1 - img) * (1 - np.asarray(c, np.float32) * clip(a)[..., None])


def step(a, b, v):
    t = clip((v - a) / (b - a))
    return t * t * (3 - 2 * t)


def silk():
    """Folded sheets of light, back to front."""
    img = rgb("0b1c78") * (1 - Y[..., None]) + rgb("1b0a4a") * Y[..., None]
    img = add(img, rgb("3f6bff"), 0.55 * np.exp(-((X - 0.72) ** 2 + (Y - 0.02) ** 2) / 0.10))
    # height at the left, slope, swing, frequency, phase, colour at the edge / deep, its tint on the right
    for o, sl, am, fr, ph, c1, c2, c3 in [
        (0.12, 0.35, 0.06, 5, 0.0, "3cc4ff", "1530c8", "2f7bff"),
        (0.42, 0.18, 0.09, 5, 1.6, "9a7bff", "3412a8", "c06bff"),
        (0.70, -0.12, 0.08, 6, 3.2, "ff6fb5", "a01478", "ff4f86"),
        (0.93, -0.25, 0.05, 6, 1.0, "ffc27a", "ff4a55", "ffb14f"),
    ]:
        d = Y - (o + sl * X + am * np.sin(X * fr + ph))
        along = rgb(c1) * (1 - X[..., None]) + rgb(c3) * X[..., None]
        k = clip(np.maximum(d, 0) / 0.30)[..., None] ** 0.8
        col = along * (1 - k) + rgb(c2) * k
        # The sheet bends: a second, softer sheen runs along with the edge.
        col = add(col, along, 0.35 * np.exp(-(((d - 0.105 - 0.03 * np.sin(X * 7 + ph)) / 0.035) ** 2)))
        img = img * (1 - 0.55 * np.exp(-np.maximum(-d, 0) / 0.045) * (d <= 0))[..., None]
        a = clip(0.5 + d * N / 2)[..., None]
        img = img * (1 - a) + col * a
        img = add(img, (1, 1, 1), (0.70 * np.exp(-((d / 0.0045) ** 2)) + 0.22 * np.exp(-np.maximum(d, 0) / 0.022)) * (d > 0))
    return img.astype(np.float32)


def ball(img, r, cx=0.5, cy=0.5):
    x, y = (X - cx) / r, (Y - cy) / r
    q = np.hypot(x, y)
    nz = np.sqrt(clip(1 - q * q))
    # Shadow, and in it the light the ball gathers.
    ex, ey = (X - cx) / (r * 1.02), (Y - cy - 0.30 * r) / (r * 0.98)
    img = over(img, (0.16, 0.01, 0.20), 0.55 * np.exp(-np.maximum(np.hypot(ex, ey) - 0.86, 0) ** 2 / 0.045))
    gx, gy = (X - cx - 0.10 * r) / (0.62 * r), (Y - cy - 1.13 * r) / (0.17 * r)
    img = add(img, (1.0, 0.66, 0.30), 0.95 * np.exp(-(gx**2 + gy**2)))
    # What is behind, upside down; tighter towards the rim, the colours a little apart there.
    k = -1.12 * (1 + 0.55 * q**4)
    ch = []
    for i, m in enumerate((-1, 0, 1)):
        s = k * (1 + 0.022 * m * q**3)
        ch.append(cv2.remap(img0[..., i], ((cx + x * r * s) * N - 0.5).astype(np.float32), ((cy + y * r * s) * N - 0.5).astype(np.float32), cv2.INTER_LINEAR, borderMode=cv2.BORDER_REFLECT))
    g = np.stack(ch, -1)
    l = g.mean(-1, keepdims=True)
    g = clip(l + (g - l) * 1.15) * 1.06
    # Body: darker just inside the rim, a clear glow at the bottom where the light leaves.
    g = over(g, (0.05, 0.03, 0.30), 0.50 * step(0.62, 0.97, q) * (1 - 0.55 * clip(y)))
    g = add(g, (0.75, 0.90, 1.0), 0.42 * np.exp(-(((q - 0.86) / 0.10) ** 2)) * step(0.15, 1.0, (y * 0.93 + x * 0.36) / np.maximum(q, 1e-3)))
    # Sky light: a broad soft window on top, its small sharp core, a bounce below right.
    wy = -(y + 0.30 + 0.42 * x * x)
    sky = step(0.0, 0.62, wy) * step(1.0, 0.90, np.hypot(x / 0.96, (y + 0.02) / 0.96))
    g = add(g, (1, 1, 1), 0.46 * sky)
    c, s = np.cos(-0.62), np.sin(-0.62)
    u, v = (x + 0.42) * c + (y + 0.60) * s, -(x + 0.42) * s + (y + 0.60) * c
    g = add(g, (1, 1, 1), 0.98 * np.exp(-(((u / 0.20) ** 2 + (v / 0.075) ** 2) ** 1.6)))
    g = add(g, (1, 1, 1), 0.55 * np.exp(-((((x - 0.50) / 0.085) ** 2 + ((y - 0.62) / 0.05) ** 2) ** 1.4)))
    # Rim.
    lit = (-y * 0.85 - x * 0.5) / np.maximum(q, 1e-3)
    g = add(g, (1, 1, 1), (0.30 + 0.70 * clip(lit) + 0.45 * clip(-lit)) * np.exp(-(((q - 0.988) / 0.011) ** 2)))
    a = clip(0.5 + (1 - q) * r * N / 2)[..., None]
    return img * (1 - a) + g * a


def tile(img):
    m = 0.03
    u, v = np.abs(X - 0.5) / (0.5 - m), np.abs(Y - 0.5) / (0.5 - m)
    d = ((u**5 + v**5) ** 0.2 - 1) * (0.5 - m)
    img = add(img, (1, 1, 1), 0.65 * np.exp(-(((d + 0.0035) / 0.0032) ** 2)) * (0.22 + 0.78 * clip(1 - Y * 1.4)))
    return np.dstack([clip(img), clip(0.5 - d * N / 2)])


img0 = silk()


def draw(r):
    return Image.fromarray((tile(ball(img0, r)) * 255 + 0.5).astype(np.uint8), "RGBA")


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    big, small = draw(0.325), draw(0.385)
    if os.environ.get("BIG"):
        big.resize((1024, 1024), Image.LANCZOS).save(os.environ["BIG"])
    ims = [(small if s <= 32 else big).resize((s, s), Image.LANCZOS) for s in sizes]
    ims[-1].save(os.path.join(here, "app.png"))
    ims[-1].save(os.path.join(here, "app.ico"), sizes=[(s, s) for s in sizes], append_images=ims[:-1])
