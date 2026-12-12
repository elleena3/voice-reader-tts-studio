"""Generate icons/icon-{16,48,128}.png (blue rounded square with a white speaker)."""
import struct, zlib, os

def png(size):
    rows = []
    for y in range(size):
        row = bytearray([0])
        for x in range(size):
            u, v = x / size, y / size
            r = 0.18
            inside = r <= u <= 1 - r or r <= v <= 1 - r or ((min(u, 1-u) - r) ** 2 + (min(v, 1-v) - r) ** 2) <= r * r
            col = (26, 86, 219, 255) if inside else (0, 0, 0, 0)
            # speaker body + cone
            if 0.22 <= u <= 0.38 and 0.40 <= v <= 0.60: col = (255, 255, 255, 255)
            if 0.38 < u <= 0.58 and abs(v - 0.5) <= (u - 0.30) * 0.9: col = (255, 255, 255, 255)
            # sound wave arc
            d = ((u - 0.58) ** 2 + (v - 0.5) ** 2) ** 0.5
            if 0.20 <= d <= 0.26 and u > 0.62: col = (255, 255, 255, 255)
            row += bytes(col)
        rows.append(bytes(row))
    raw = b''.join(rows)
    def chunk(t, d):
        c = struct.pack('>I', len(d)) + t + d
        return c + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', size, size, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b''))

out = os.path.join(os.path.dirname(__file__), '..', 'icons')
os.makedirs(out, exist_ok=True)
for s in (16, 48, 128):
    with open(os.path.join(out, f'icon-{s}.png'), 'wb') as f:
        f.write(png(s))
