#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Host side of camraw: MIPI RAW10 (packed, 4 pixels in 5 bytes) to a
half-resolution RGB PPM, once per Bayer order.

usage: debayer.py FRAME.raw10 OUTPREFIX [--w 2880] [--h 2160] [--stride 3600]
                  [--black 64] [--orders RGGB,GRBG,GBRG,BGGR] [--no-wb]

Each 2x2 Bayer quad becomes one pixel: black level subtracted, the two
greens averaged, gray-world white balance (unless --no-wb), scaled so the
99.5th percentile is white, gamma 2.2. Pure Python, no numpy needed.
"""
import argparse


def unpack_row(d, off, w):
    """10-bit values of one RAW10 line."""
    out = [0] * w
    for g in range(w // 4):
        b = d[off + 5 * g: off + 5 * g + 5]
        lo = b[4]
        out[4 * g] = (b[0] << 2) | (lo & 3)
        out[4 * g + 1] = (b[1] << 2) | ((lo >> 2) & 3)
        out[4 * g + 2] = (b[2] << 2) | ((lo >> 4) & 3)
        out[4 * g + 3] = (b[3] << 2) | ((lo >> 6) & 3)
    return out


# Positions of R, G1, G2, B in the 2x2 quad as (row, col).
ORDERS = {
    'RGGB': ((0, 0), (0, 1), (1, 0), (1, 1)),
    'GRBG': ((0, 1), (0, 0), (1, 1), (1, 0)),
    'GBRG': ((1, 0), (0, 0), (1, 1), (0, 1)),
    'BGGR': ((1, 1), (0, 1), (1, 0), (0, 0)),
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('raw')
    ap.add_argument('out')
    ap.add_argument('--w', type=int, default=2880)
    ap.add_argument('--h', type=int, default=2160)
    ap.add_argument('--stride', type=int, default=3600)
    ap.add_argument('--black', type=int, default=64)
    ap.add_argument('--orders', default='RGGB,GRBG,GBRG,BGGR')
    ap.add_argument('--no-wb', action='store_true')
    a = ap.parse_args()
    d = open(a.raw, 'rb').read()
    W, H = a.w, a.h
    rows = [[max(0, v - a.black) for v in unpack_row(d, y * a.stride, W)] for y in range(H)]
    allv = sorted(v for r in rows[::16] for v in r[::16])
    print('10-bit (black-subtracted) min %d median %d p99.5 %d max %d' % (
        allv[0], allv[len(allv) // 2], allv[int(len(allv) * 0.995)], allv[-1]))
    for name in a.orders.split(','):
        pr, pg1, pg2, pb = ORDERS[name]
        R, G, B = [], [], []
        for y in range(0, H - 1, 2):
            q = (rows[y], rows[y + 1])
            r0, r1 = q[pr[0]], q[pb[0]]
            g0, g1 = q[pg1[0]], q[pg2[0]]
            for x in range(0, W - 1, 2):
                R.append(r0[x + pr[1]])
                G.append((g0[x + pg1[1]] + g1[x + pg2[1]]) / 2)
                B.append(r1[x + pb[1]])
        if a.no_wb:
            gr = gb = 1.0
        else:
            sg = sum(G) or 1
            gr = sg / (sum(R) or 1)
            gb = sg / (sum(B) or 1)
        lum = sorted(G[::7])
        top = max(1.0, lum[int(len(lum) * 0.995)] * 1.1)
        lut = [min(255, int(255 * (min(1.0, i / 1023.0) ** (1 / 2.2)))) for i in range(1024)]
        k = 1023.0 / top
        px = bytearray()
        for r, g, b in zip(R, G, B):
            px += bytes((lut[min(1023, int(r * gr * k))], lut[min(1023, int(g * k))], lut[min(1023, int(b * gb * k))]))
        with open('%s_%s.ppm' % (a.out, name), 'wb') as f:
            f.write(b'P6 %d %d 255\n' % (W // 2, H // 2))
            f.write(px)
        print('%s: wb gains R %.2f B %.2f' % (name, gr, gb))


if __name__ == '__main__':
    main()
