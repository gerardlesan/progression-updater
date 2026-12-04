#!/usr/bin/env python3
"""Rebuilds the app icon from the Progression Modpack's own artwork.

The emblem (the round "P" mark) is cut out of the main collection's Steam
Workshop preview image, which is the same artwork the modpack uses elsewhere.
The emblem is pure neutral grey and black while the artwork's background is
teal, so the background is removed by colour: the black outline's soft edge
is unmixed against the teal to get a clean alpha channel.

Usage: python3 assets/make_icon.py [source.png]
Without an argument the preview is downloaded from Steam.
Needs Pillow and NumPy.
"""

import io
import sys
import urllib.request
from collections import deque
from pathlib import Path

import numpy as np
from PIL import Image, ImageFilter

PREVIEW_URL = (
    "https://images.steamusercontent.com/ugc/16620257769831467936/"
    "411A1F967AADCD81196C278DDDBD3A698D8FEF80/"
)
# Where the emblem sits in the 1080x1080 preview (generous; trimmed below).
REGION = (0, 700, 300, 1060)
# Teal background chroma (G - R) measured on the artwork.
BG_CHROMA = 17.0
SIZES = (16, 24, 32, 48, 64, 128, 256, 512)
OUT = Path(__file__).resolve().parent


def load_source() -> Image.Image:
    if len(sys.argv) > 1:
        return Image.open(sys.argv[1])
    with urllib.request.urlopen(PREVIEW_URL, timeout=30) as resp:
        return Image.open(io.BytesIO(resp.read()))


def largest_component(mask: np.ndarray) -> np.ndarray:
    h, w = mask.shape
    seen = np.zeros_like(mask, dtype=bool)
    best: list[tuple[int, int]] = []
    for y0, x0 in zip(*np.nonzero(mask)):
        if seen[y0, x0]:
            continue
        comp, queue = [], deque([(y0, x0)])
        seen[y0, x0] = True
        while queue:
            y, x = queue.popleft()
            comp.append((y, x))
            for dy, dx in ((1, 0), (-1, 0), (0, 1), (0, -1)):
                ny, nx = y + dy, x + dx
                if 0 <= ny < h and 0 <= nx < w and mask[ny, nx] and not seen[ny, nx]:
                    seen[ny, nx] = True
                    queue.append((ny, nx))
        if len(comp) > len(best):
            best = comp
    out = np.zeros_like(mask, dtype=bool)
    ys, xs = zip(*best)
    out[list(ys), list(xs)] = True
    return out


def dilate(mask: np.ndarray, steps: int) -> np.ndarray:
    out = mask.copy()
    for _ in range(steps):
        grown = out.copy()
        grown[1:, :] |= out[:-1, :]
        grown[:-1, :] |= out[1:, :]
        grown[:, 1:] |= out[:, :-1]
        grown[:, :-1] |= out[:, 1:]
        out = grown
    return out


def erode(mask: np.ndarray, steps: int) -> np.ndarray:
    return ~dilate(~mask, steps)


def fit_circle(xs: np.ndarray, ys: np.ndarray) -> tuple[float, float, float]:
    """Least-squares circle through points (algebraic fit)."""
    a = np.column_stack([xs, ys, np.ones_like(xs)])
    b = xs**2 + ys**2
    c, *_ = np.linalg.lstsq(a, b, rcond=None)
    cx, cy = c[0] / 2, c[1] / 2
    return cx, cy, float(np.sqrt(c[2] + cx**2 + cy**2))


def clip_to_arc(emblem: np.ndarray, alpha: np.ndarray) -> np.ndarray:
    """The D's outer edge is a circular arc. Fit it on the right-hand contour
    (dropping points bent by nearby artwork) and clip anything outside it, so
    the arc is smooth where the background art touched the emblem."""
    h, w = emblem.shape
    ys, xs = np.nonzero(emblem)
    x0, x1 = xs.min(), xs.max()
    edge = emblem & ~erode(emblem, 1)
    ey, ex = np.nonzero(edge)
    # The outermost edge pixel on each row of the right third is on the arc.
    right = ex > x0 + 0.7 * (x1 - x0)
    pts = {}
    for y, x in zip(ey[right], ex[right]):
        pts[y] = max(pts.get(y, 0), x)
    py = np.array(list(pts.keys()), float)
    px = np.array(list(pts.values()), float) + 0.5
    keep = np.ones_like(px, bool)
    for _ in range(4):
        cx, cy, r = fit_circle(px[keep], py[keep])
        err = np.abs(np.hypot(px - cx, py - cy) - r)
        keep = err < max(1.0, 2.0 * np.median(err[keep]))
    gy, gx = np.mgrid[0:h, 0:w].astype(float)
    inside = np.clip(r - np.hypot(gx + 0.5 - cx, gy + 0.5 - cy) + 0.5, 0.0, 1.0)
    # Only the D (right of the circle's centre line) is bounded by the arc.
    return np.where(gx >= cx - 1, np.minimum(alpha, inside), alpha)


def smooth(rgb: np.ndarray, alpha: np.ndarray) -> Image.Image:
    """Supersamples, blurs and re-thresholds the alpha so the contour is smooth
    instead of following the source's pixel steps."""
    scale = 4
    h, w = alpha.shape
    big = (w * scale, h * scale)
    a = Image.fromarray((alpha * 255).astype(np.uint8), "L").resize(big, Image.BICUBIC)
    a = a.filter(ImageFilter.GaussianBlur(radius=scale * 0.9))
    a = np.asarray(a).astype(float) / 255.0
    # Smoothstep around the 50% contour keeps the edge crisp but rounded.
    lo, hi = 0.38, 0.62
    t = np.clip((a - lo) / (hi - lo), 0.0, 1.0)
    a = t * t * (3 - 2 * t)
    c = Image.fromarray(rgb.astype(np.uint8), "RGB").resize(big, Image.BICUBIC)
    rgba = np.dstack([np.asarray(c), (a * 255).astype(np.uint8)])
    return Image.fromarray(rgba, "RGBA").resize((w * 2, h * 2), Image.LANCZOS)


def main() -> None:
    src = np.asarray(load_source().convert("RGB").crop(REGION)).astype(float)
    r, g, b = src[..., 0], src[..., 1], src[..., 2]
    spread = np.max(src, axis=2) - np.min(src, axis=2)

    # Emblem core: neutral (grey) pixels. The background is teal, so its spread is larger.
    core = spread <= 6
    # Line art drawn near the emblem is neutral too; eroding first breaks the
    # thin strokes that touch it, then the emblem grows back inside `core`.
    emblem = largest_component(erode(core, 3))
    emblem = dilate(emblem, 3) & core

    # Soft edge: near the emblem, alpha falls off with the teal chroma.
    near = dilate(emblem, 2)
    chroma = np.clip(((g - r) + (b - r)) / 2.0, 0, None)
    alpha = np.clip(1.0 - chroma / BG_CHROMA, 0.0, 1.0)
    alpha = np.where(emblem, 1.0, np.where(near, alpha, 0.0))

    alpha = clip_to_arc(emblem, alpha)

    # Unmix the edge pixels: what is left after removing the teal is the black outline.
    rgb = np.where(emblem[..., None], src, 0.0)

    img = smooth(rgb, alpha)
    img = img.crop(img.getbbox())

    # Square canvas with a small margin.
    side = int(max(img.size) * 1.08)
    canvas = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    canvas.paste(img, ((side - img.width) // 2, (side - img.height) // 2), img)

    canvas.resize((512, 512), Image.LANCZOS).save(OUT / "progressionupdticon.png")
    for size in SIZES:
        canvas.resize((size, size), Image.LANCZOS).save(
            OUT / "icons" / f"progressionupdticon-{size}.png"
        )
    # Windows exe and installer icon (embedded by build.rs and the Inno script).
    canvas.resize((256, 256), Image.LANCZOS).save(
        OUT / "progressionupdticon.ico", sizes=[(s, s) for s in SIZES if s <= 256]
    )
    print(f"emblem {img.size}, wrote progressionupdticon.png/.ico and {len(SIZES)} sizes")


if __name__ == "__main__":
    (OUT / "icons").mkdir(exist_ok=True)
    main()
