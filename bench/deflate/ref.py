# deflate: the same 500,000 words (about 3 MB) through Python's zlib, zlib
# at level 6 and gzip at level 1, and read back. The input's length, the
# lengths read back and their CRC-32s must match expected.txt; the
# compressed lengths are zlib's, which Mimic's deflate (and main.c and
# main.rs, the same code) need not match byte for byte: expected.txt holds
# theirs, a little smaller here.
import gzip, zlib

def mix(v):
    m = (1 << 64) - 1
    x = (v + 1) * 0x9E3779B97F4A7C15 & m
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9 & m
    x = (x ^ x >> 27) * 0x94D049BB133111EB & m
    return (x ^ x >> 31) >> 1

out = bytearray()
for j in range(500000):
    w0 = mix(j) % 1000
    w = w0 * w0 // 1000
    out += bytes(97 + (w * 31 + k * 17 + w // 7) % 26 for k in range(2 + w % 7))
    out.append(10 if mix(j + 7777777) % 10 == 0 else 32)
data = bytes(out)
z = zlib.compress(data, 6)
g = gzip.compress(data, 1, mtime=0)
back, back2 = zlib.decompress(z), gzip.decompress(g)
print(len(data), len(z), len(g), len(back), zlib.crc32(back), zlib.crc32(back2))
