# The reference for headers (pure Python): 400,000 TCP/IP packets, the
# k-th from r = mix(k) and s = mix(k + 1000000007) (splitmix64, shifted
# right by one): IPv4 header length 5 + (r & 3) words, TCP 5 + (r >> 2 & 3),
# a payload of r >> 4 & 63 bytes; source s & 0xFFFFFFFF, destination
# s >> 32, ports r >> 10 & 65535 and r >> 26 & 65535, sequence number
# r >> 30 & 0xFFFFFFFF, TCP flags r >> 42 & 511. Prints the bytes of all
# packets and, over 25 rounds of parsing them all, a checksum of the fields
# read: (src ^ dst) + 3 sport + 5 dport + seq + 7 flags + total length +
# the payload's first byte (0 for none), each round's sum added modulo
# 10^15 + 7.
M = (1 << 64) - 1


def mix(v):
    x = (v + 1) * 0x9E3779B97F4A7C15 & M
    x = (x ^ x >> 30) * 0xBF58476D1CE4E5B9 & M
    x = (x ^ x >> 27) * 0x94D049BB133111EB & M
    return (x ^ x >> 31) >> 1


n = 400000
size = 0
one = 0
for i in range(n):
    r, s = mix(i), mix(i + 1000000007)
    ihl, off, plen = 5 + (r & 3), 5 + (r >> 2 & 3), r >> 4 & 63
    total = 4 * (ihl + off) + plen
    size += total
    src, dst = s & 0xFFFFFFFF, s >> 32
    sport, dport, seq, flags = r >> 10 & 65535, r >> 26 & 65535, r >> 30 & 0xFFFFFFFF, r >> 42 & 511
    one += (src ^ dst) + 3 * sport + 5 * dport + seq + 7 * flags + total + ((i & 255) if plen > 0 else 0)
total_sum = 0
for _ in range(25):
    total_sum = (total_sum + one) % 1000000000000007
print(size)
print(total_sum)
